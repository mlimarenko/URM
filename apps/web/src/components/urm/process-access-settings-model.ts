import type { GrantNoticePolicy, GrantNoticeStage } from '@/api';
import {
  isNotificationEmail,
  parseNotificationEmails,
} from '@/components/notifications/process-notification-model';
import type { MessageKey } from '@/i18n/messages';
import { isSourceId } from '@/lib/sourceOptions';

export const NOTICE_MAX_STAGES = 20;
const NOTICE_UNITS = { days: 86_400, hours: 3_600, minutes: 60, seconds: 1 } as const;
const MAX_NOTICE_SECONDS = 315_360_000;

/** Editable units and address text are form state, not a second API contract. */
export interface GrantNoticeStageDraft {
  id: string;
  timing: 'before_expiry' | 'expired';
  amount: number;
  unit: keyof typeof NOTICE_UNITS;
  recipient: 'holder' | 'manager' | 'addresses';
  addresses: string;
  sourceId: string;
  subject: string;
  body: string;
}

export interface GrantNoticeDraft {
  stages: GrantNoticeStageDraft[];
}

export interface GrantNoticeStageErrors {
  timing?: MessageKey;
  source?: MessageKey;
  recipients?: MessageKey;
  subject?: MessageKey;
  body?: MessageKey;
}

export interface GrantNoticePolicyErrors {
  policy?: MessageKey;
  stages?: Record<string, GrantNoticeStageErrors>;
}

export function newNoticeStage(): GrantNoticeStageDraft {
  return {
    id: crypto.randomUUID(),
    timing: 'before_expiry',
    amount: Number.NaN,
    unit: 'days',
    recipient: 'holder',
    addresses: '',
    sourceId: '',
    subject: '',
    body: '',
  };
}

export function noticeDuration(seconds: number): Pick<GrantNoticeStageDraft, 'amount' | 'unit'> {
  for (const unit of ['days', 'hours', 'minutes'] as const) {
    if (seconds % NOTICE_UNITS[unit] === 0) return { amount: seconds / NOTICE_UNITS[unit], unit };
  }
  return { amount: seconds, unit: 'seconds' };
}

export function noticeDraft(policy: GrantNoticePolicy): GrantNoticeDraft {
  return {
    stages: policy.stages.map((stage: GrantNoticeStage) => ({
      id: stage.id,
      timing: stage.timing.kind,
      ...noticeDuration(stage.timing.kind === 'before_expiry' ? stage.timing.offset_seconds : 0),
      recipient: stage.recipients.kind,
      addresses: stage.recipients.kind === 'addresses' ? stage.recipients.addresses.join('\n') : '',
      sourceId: stage.source_id,
      subject: stage.subject,
      body: stage.body,
    })),
  };
}

export function noticePolicy(draft: GrantNoticeDraft): GrantNoticePolicy {
  return {
    stages: draft.stages.map((stage) => ({
      id: stage.id,
      timing:
        stage.timing === 'expired'
          ? { kind: 'expired' as const }
          : {
              kind: 'before_expiry' as const,
              offset_seconds: stage.amount * NOTICE_UNITS[stage.unit],
            },
      recipients:
        stage.recipient === 'addresses'
          ? { kind: 'addresses' as const, addresses: parseNotificationEmails(stage.addresses) }
          : { kind: stage.recipient },
      source_id: stage.sourceId,
      subject: stage.subject,
      body: stage.body,
    })),
  };
}

function textError(value: string, subject: boolean): MessageKey | undefined {
  const limit = subject ? 160 : 4000;
  if (
    (subject && !value.trim()) ||
    Array.from(value).length > limit ||
    Array.from(value).some((character) => {
      const code = character.codePointAt(0) ?? 0;
      return (code < 32 && (subject || ![9, 10].includes(code))) || (code >= 127 && code <= 159);
    })
  )
    return subject ? 'notificationInvalidSubject' : 'notificationInvalidBody';
  if (/\{\{|\{%/.test(value)) return 'notificationExpressionsUnsupported';
  const allowed = new Set(['person_display_name', 'group_external_id', 'expiry', 'days']);
  if (Array.from(value.matchAll(/\{([^{}]*)\}/g)).some((match) => !allowed.has(match[1] ?? '')))
    return 'grantNoticePlaceholderInvalid';
  return undefined;
}

function recipientError(stage: GrantNoticeStageDraft): MessageKey | undefined {
  if (stage.recipient !== 'addresses') return undefined;
  const addresses = parseNotificationEmails(stage.addresses);
  if (!addresses.length) return 'notificationSmtpRecipientsRequired';
  if (addresses.length > 100) return 'notificationSmtpRecipientsLimit';
  if (
    addresses.some((address) => !isNotificationEmail(address)) ||
    new Set(addresses.map((address) => address.toLowerCase())).size !== addresses.length
  )
    return 'notificationSmtpRecipientsInvalid';
  return undefined;
}

function noticeStageErrors(stage: GrantNoticeStageDraft, seconds: number): GrantNoticeStageErrors {
  const errors: GrantNoticeStageErrors = {};
  if (
    stage.timing === 'before_expiry' &&
    (!Number.isInteger(seconds) || seconds < 0 || seconds > MAX_NOTICE_SECONDS)
  )
    errors.timing = 'grantNoticeDurationInvalid';
  if (!isSourceId(stage.sourceId)) errors.source = 'notificationSmtpSourceRequired';
  const recipients = recipientError(stage);
  if (recipients) errors.recipients = recipients;
  const subject = textError(stage.subject, true);
  const body = textError(stage.body, false);
  if (subject) errors.subject = subject;
  if (body) errors.body = body;
  return errors;
}

export function grantNoticePolicyErrors(draft: GrantNoticeDraft): GrantNoticePolicyErrors {
  const errors: GrantNoticePolicyErrors = {};
  if (
    draft.stages.length > NOTICE_MAX_STAGES ||
    new Set(draft.stages.map((stage) => stage.id)).size !== draft.stages.length
  )
    errors.policy = 'grantNoticeStageLimit';
  const stages: Record<string, GrantNoticeStageErrors> = {};
  let previousOffset = Number.POSITIVE_INFINITY;
  for (const stage of draft.stages) {
    const seconds = stage.timing === 'expired' ? -1 : stage.amount * NOTICE_UNITS[stage.unit];
    const row = noticeStageErrors(stage, seconds);
    if (Number.isFinite(seconds) && seconds > previousOffset)
      errors.policy = 'grantNoticeOrderInvalid';
    previousOffset = seconds;
    if (Object.keys(row).length) stages[stage.id] = row;
  }
  if (Object.keys(stages).length) errors.stages = stages;
  return errors;
}

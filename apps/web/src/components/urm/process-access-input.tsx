import { useContext, useEffect, useState } from 'react';
import type { GrantNoticePolicy } from '@/api';
import { Button } from '@/components/ui/button';
import { isObject } from '@/components/forms/schema-model';
import { useText } from '@/i18n/messages';
import { SaveGuardContext } from './canvas/inspector/save-guard';
import { ProcessAccessSettings } from './process-access-settings';
import {
  grantNoticePolicyErrors,
  noticeDraft,
  noticePolicy,
  type GrantNoticeDraft,
} from './process-access-settings-model';

/** Structural reading allows incomplete draft fields to remain editable. Bounds
 * are checked by the shared editor model and the authoritative API policy. */
function onlyKeys(value: Record<string, unknown>, allowed: readonly string[]): boolean {
  return Object.keys(value).every((key) => allowed.includes(key));
}

function readTiming(value: unknown): GrantNoticePolicy['stages'][number]['timing'] | null {
  if (!isObject(value)) return null;
  if (value.kind === 'expired' && onlyKeys(value, ['kind'])) return { kind: 'expired' };
  if (
    value.kind === 'before_expiry' &&
    onlyKeys(value, ['kind', 'offset_seconds']) &&
    typeof value.offset_seconds === 'number'
  )
    return { kind: 'before_expiry', offset_seconds: value.offset_seconds };
  return null;
}

function readRecipients(value: unknown): GrantNoticePolicy['stages'][number]['recipients'] | null {
  if (!isObject(value)) return null;
  if ((value.kind === 'holder' || value.kind === 'manager') && onlyKeys(value, ['kind']))
    return { kind: value.kind };
  if (
    value.kind === 'addresses' &&
    onlyKeys(value, ['kind', 'addresses']) &&
    Array.isArray(value.addresses) &&
    value.addresses.every((address: unknown) => typeof address === 'string')
  )
    return { kind: 'addresses', addresses: value.addresses };
  return null;
}

function literalPolicy(value: unknown): GrantNoticePolicy | null {
  if (!isObject(value) || !onlyKeys(value, ['stages']) || !Array.isArray(value.stages)) return null;
  const stages: GrantNoticePolicy['stages'] = [];
  for (const raw of value.stages) {
    if (
      !isObject(raw) ||
      !onlyKeys(raw, ['id', 'source_id', 'subject', 'body', 'timing', 'recipients']) ||
      typeof raw.id !== 'string' ||
      typeof raw.source_id !== 'string' ||
      typeof raw.subject !== 'string' ||
      typeof raw.body !== 'string'
    )
      return null;
    const timing = readTiming(raw.timing);
    const recipients = readRecipients(raw.recipients);
    if (!timing || !recipients) return null;
    stages.push({
      id: raw.id,
      source_id: raw.source_id,
      subject: raw.subject,
      body: raw.body,
      timing,
      recipients,
    });
  }
  return { stages };
}

function draftFrom(value: unknown): GrantNoticeDraft | null {
  const policy = literalPolicy(value);
  return policy ? noticeDraft(policy) : null;
}

/** Only the owning inspector changes the process draft; there is no grant API
 * call. Track the serialized source so undo resets fields without resetting a
 * user's chosen units after this component's own controlled change. */
export function ProcessAccessInput({
  value,
  onChange,
}: Readonly<{
  value: unknown;
  onChange: (policy: GrantNoticePolicy) => void;
}>) {
  const t = useText();
  const source = JSON.stringify(value);
  const [state, setState] = useState(() => ({ source, draft: draftFrom(value) }));
  if (state.source !== source) setState({ source, draft: draftFrom(value) });
  const draft = state.source === source ? state.draft : draftFrom(value);
  const errors = draft ? grantNoticePolicyErrors(draft) : {};
  const invalid = draft === null || Object.keys(errors).length > 0;
  const registerSaveGuard = useContext(SaveGuardContext);
  useEffect(() => {
    if (!registerSaveGuard) return undefined;
    return registerSaveGuard({ hasDraft: invalid, guard: () => !invalid });
  }, [registerSaveGuard, invalid]);

  if (!draft)
    return (
      <div className="flex flex-col gap-2">
        <p role="alert" className="text-sm text-danger">
          {t('processAccessLiteralNoticesRequired')}
        </p>
        <Button
          type="button"
          variant="outline"
          onClick={() => {
            onChange({ stages: [] });
          }}
        >
          {t('processAccessNoExternalNotices')}
        </Button>
      </div>
    );
  return (
    <ProcessAccessSettings
      value={draft}
      errors={errors}
      attempted
      onChange={(next) => {
        const policy = noticePolicy(next);
        setState({ source: JSON.stringify(policy), draft: next });
        onChange(policy);
      }}
    />
  );
}

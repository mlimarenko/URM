import { useRef, useState } from 'react';
import { useMutation, useQueryClient } from '@tanstack/react-query';

import { api, ApiError, type AccessEntry, type TemplateListItem } from '@/api';
import { DateTimePickerField } from '@/components/forms/entity-pickers';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useSession } from '@/hooks/use-session';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { humanText } from '@/lib/account-label';
import { formatDateTime } from '@/lib/format';

export type Intent = 'expiry' | 'revoke';

type Result = 'accepted' | 'denied' | 'unknown' | 'failed' | 'invalid';

async function submitEntry(
  entry: AccessEntry,
  revoke: boolean,
  date: string,
  catalog: readonly TemplateListItem[],
): Promise<Result> {
  const { grant, person_id, account_id, group_id } = entry;
  let sent = false;
  try {
    const target = { person_id, account_id, group_id };
    const check = grant
      ? await api.checkAccessEligibility(
          revoke
            ? { action: 'access.revoke', scope: 'grant', person_id, grant_id: grant.id }
            : { action: 'access.renew', person_id, grant_id: grant.id },
        )
      : await api.checkAccessEligibility({ action: 'access.adopt', ...target });
    if (!check.eligible) return 'denied';
    const name = grant
      ? revoke
        ? 'access-revoke'
        : 'access-renew'
      : revoke
        ? 'access-remove-observed'
        : 'access-adopt';
    const process = catalog.find((item) => item.name === name && item.is_system && item.published);
    if (!process) return 'denied';
    const variables = {
      ...(grant ? { person_id, grant_id: grant.id } : { ...target, accept_management: true }),
      ...(!revoke ? { expires_at: date } : {}),
    };
    const preflight = await api.preflightTemplate(name, variables, process.revision);
    if (!preflight.valid || preflight.issues.length) return 'denied';
    sent = true;
    await api.runTemplate(name, variables, process.revision);
    return 'accepted';
  } catch (error) {
    if (!sent || (error instanceof ApiError && error.status >= 400 && error.status < 500))
      return 'failed';
    return 'unknown';
  }
}

export function AccessActionDialog({
  entries,
  intent,
  onClose,
}: Readonly<{ entries: AccessEntry[]; intent: Intent; onClose: () => void }>) {
  const { can } = useSession();
  const t = useText();
  const ru = useLanguage().language === 'ru';
  const client = useQueryClient();
  const lock = useRef(false);
  const [date, setDate] = useState('');
  const [now, setNow] = useState(Date.now);
  const earliest = Math.max(
    0,
    ...entries.map(({ grant }) => (grant?.expires_at ? Date.parse(grant.expires_at) : 0)),
  );
  const valid = (at = now) => Date.parse(date) > Math.max(at, earliest);
  const revoke = intent === 'revoke';
  const many = entries.length > 1;
  const title = revoke
    ? ru
      ? 'Отозвать доступ'
      : 'Revoke access'
    : earliest
      ? t('accessRenewTitle')
      : ru
        ? 'Задать срок'
        : 'Set expiry';
  const results: Record<Result, string> = {
    accepted: ru ? 'Заявка отправлена' : 'Request submitted',
    denied: t('grantNotEligible'),
    unknown: t('grantRequestUnknown'),
    failed: t('grantNotSent'),
    invalid: t('accessRenewDeadlineInvalid'),
  };
  const [outcomes, setOutcomes] = useState<Result[]>([]);
  const submit = useMutation({
    retry: false,
    mutationFn: async () => {
      const catalog = await api.listTemplates({ published_only: true });
      for (const [index, entry] of entries.entries()) {
        if (outcomes[index] && outcomes[index] !== 'invalid') continue;
        const result =
          !revoke && !valid(Date.now())
            ? 'invalid'
            : can('access.manage') && can('runs.start') && can('access.read')
              ? await submitEntry(entry, revoke, date, catalog)
              : 'denied';
        setOutcomes((previous) => {
          const next = [...previous];
          next[index] = result;
          return next;
        });
      }
    },
  });
  const close = () => {
    if (submit.isPending) return;
    onClose();
    if (outcomes.length) {
      for (const key of ['access-inventory', 'grants', 'person-history', 'runs', 'people'])
        void client.invalidateQueries({ queryKey: [key] });
    }
  };
  const correcting = outcomes.includes('invalid');
  const done = (submit.isSuccess && !correcting) || submit.isError;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent className="grid-cols-1 [overflow-wrap:anywhere]">
        <DialogHeader>
          <DialogTitle>{done ? t('grantResults') : title}</DialogTitle>
          <DialogDescription>
            {done
              ? ru
                ? 'Результаты принятых заявок появятся в запусках.'
                : 'Check Runs for the outcome of accepted requests.'
              : revoke
                ? ru
                  ? 'Сотрудник потеряет доступ через выбранные группы.'
                  : 'Access through the selected groups will be removed.'
                : ru
                  ? 'В указанную дату URM отзовёт выбранные доступы.'
                  : 'URM will revoke the selected access on this date.'}
          </DialogDescription>
        </DialogHeader>
        <ul className="max-h-[34dvh] divide-y overflow-y-auto" aria-live="polite">
          {entries.map((entry, i) => (
            <li className="py-2 text-sm" key={entry.grant?.id ?? entry.id}>
              <strong>{humanText(entry.group_name)}</strong>
              <div className="text-xs text-muted-foreground">
                {humanText(entry.person_name) ?? t('tablePerson')} · {humanText(entry.account_name)}{' '}
                · {entry.source_name}
              </div>
              {entry.grant?.expires_at && (
                <p className="text-xs">
                  {t('accessCurrentDeadline', { date: formatDateTime(entry.grant.expires_at) })}
                </p>
              )}
              {outcomes[i] && (
                <output className={outcomes[i] === 'accepted' ? 'text-ok' : 'text-danger'}>
                  {results[outcomes[i]]}
                </output>
              )}
            </li>
          ))}
        </ul>
        {submit.isError && <p role="alert">{t('grantNotSent')}</p>}
        {!revoke && !done && (
          <fieldset disabled={submit.isPending} className="min-w-0">
            <DateTimePickerField
              name="expires_at"
              required
              value={date}
              label={t('accessDeadline')}
              attributes={{
                'aria-label': t('accessDeadline'),
                'data-form-field': 'expires_at',
              }}
              onChange={(v) => {
                setNow(Date.now());
                setDate(typeof v === 'string' ? v : '');
              }}
              help={
                date && !valid() ? (
                  <span role="alert">{t('accessRenewDeadlineInvalid')}</span>
                ) : null
              }
            />
          </fieldset>
        )}
        <DialogFooter>
          <Button variant="outline" disabled={submit.isPending} onClick={close}>
            {t(done ? 'close' : 'cancel')}
          </Button>
          {!done && (
            <Button
              variant={revoke ? 'destructive' : 'default'}
              disabled={submit.isPending || (!revoke && !valid())}
              onClick={() => {
                if (!valid(Date.now()) && !revoke) {
                  setNow(Date.now());
                  return;
                }
                if (!lock.current) {
                  lock.current = true;
                  submit.mutate(undefined, {
                    onSettled: () => {
                      lock.current = false;
                    },
                  });
                }
              }}
            >
              {title}
              {many
                ? ` (${String(correcting ? outcomes.filter((result) => result === 'invalid').length : entries.length)})`
                : ''}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

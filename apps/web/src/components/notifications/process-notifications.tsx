import { useId, useState } from 'react';
import { Bell, Plus, X } from 'lucide-react';
import { api, type NotificationChannel, type ProcessNotificationRule } from '@/api';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Textarea } from '@/components/ui/textarea';
import { ErrorState } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { useSmtpSources } from '@/hooks/use-smtp-sources';
import { useText } from '@/i18n/messages';
import { SourceCreateButton } from '@/components/urm/source-dialog';
import {
  PrincipalChips,
  PrincipalPicker,
  type PrincipalPickerLabels,
} from '@/components/urm/principal-picker';
import type { PrincipalLoader } from '@/hooks/use-principal-names';
import {
  NOTIFICATION_CHANNELS,
  NOTIFICATION_EVENTS,
  nextNotificationRuleId,
  normalizeNotificationRule,
  notificationRuleProblem,
  parseNotificationEmails,
  selectedNotificationChannels,
} from './process-notification-model';

type Text = ReturnType<typeof useText>;

/**
 * Текстовая сводка каналов. Для одного портала сохраняется прежняя подпись
 * «Канал: портал»; иначе перечисляются выбранные каналы.
 */
function channelSummaryText(channels: readonly NotificationChannel[], t: Text): string {
  if (channels.length === 1 && channels[0] === 'portal') return t('notificationChannel');
  const names = channels.map((channel) =>
    t(channel === 'portal' ? 'notificationChannelPortal' : 'notificationChannelSmtp'),
  );
  return t('notificationChannelsSummary', { channels: names.join(', ') });
}

function recipientLabels(t: Text): PrincipalPickerLabels {
  return {
    label: t('notificationOtherRecipients'),
    search: t('notificationRecipientSearch'),
    selected: t('notificationOtherRecipients'),
    empty: t('notificationRecipientEmpty'),
    unavailable: t('notificationRecipientUnavailable'),
    shown: (shown, total) => t('notificationRecipientsShown', { shown, total }),
    remove: (name) => t('notificationRemoveRecipient', { name }),
  };
}

/** The notification endpoint keeps its own guard; the shared picker only reads. */
const loadNotificationRecipients: PrincipalLoader = (query) =>
  api.listNotificationRecipients(query);

function ChannelsEditor({
  channels,
  onChange,
}: Readonly<{
  channels: readonly NotificationChannel[];
  onChange: (channels: NotificationChannel[]) => void;
}>) {
  const t = useText();
  const id = useId();
  const toggle = (channel: NotificationChannel, checked: boolean) => {
    onChange(
      checked
        ? NOTIFICATION_CHANNELS.filter((entry) => entry === channel || channels.includes(entry))
        : channels.filter((entry) => entry !== channel),
    );
  };
  return (
    <fieldset className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0">
      <legend className="text-sm font-medium">{channelSummaryText(channels, t)}</legend>
      <p className="text-xs text-muted-foreground">{t('notificationChannelsHint')}</p>
      {NOTIFICATION_CHANNELS.map((channel) => (
        <div key={channel} className="flex items-start gap-2">
          <Checkbox
            id={`${id}-${channel}`}
            checked={channels.includes(channel)}
            onCheckedChange={(checked) => {
              toggle(channel, checked === true);
            }}
          />
          <label className="text-sm font-medium" htmlFor={`${id}-${channel}`}>
            {t(channel === 'portal' ? 'notificationChannelPortal' : 'notificationChannelSmtp')}
          </label>
        </div>
      ))}
    </fieldset>
  );
}

function SmtpDeliveryEditor({
  rule,
  onChange,
  describedBy,
}: Readonly<{
  rule: ProcessNotificationRule;
  onChange: (rule: ProcessNotificationRule) => void;
  describedBy: string | undefined;
}>) {
  const t = useText();
  const { can } = useSession();
  const sourceId = useId();
  const recipientsId = useId();
  const sources = useSmtpSources(true);
  const options = sources.data ?? [];
  const current = rule.smtp?.source_id ?? '';
  const known = options.some((source) => source.id === current);
  const showFallback = !sources.isPending && current.length > 0 && !known;
  const [text, setText] = useState(() => (rule.smtp?.recipients ?? []).join('\n'));
  const updateRecipients = (value: string) => {
    setText(value);
    onChange({
      ...rule,
      smtp: {
        source_id: rule.smtp?.source_id ?? '',
        recipients: parseNotificationEmails(value),
      },
    });
  };
  const updateSource = (value: string) => {
    onChange({
      ...rule,
      smtp: { source_id: value, recipients: rule.smtp?.recipients ?? [] },
    });
  };
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex flex-col gap-2">
        <label className="text-sm font-medium" htmlFor={sourceId}>
          {t('notificationSmtpSource')}
        </label>
        {sources.error ? (
          <ErrorState error={sources.error} onRetry={sources.refetch} compact />
        ) : null}
        <div className="flex items-center gap-1.5">
          <Select
            value={current}
            onValueChange={updateSource}
            disabled={!can('sources.manage') || (sources.isSuccess && !options.length && !current)}
          >
            <SelectTrigger id={sourceId} aria-describedby={describedBy} className="flex-1">
              <SelectValue placeholder={t('notificationSmtpSourcePlaceholder')} />
            </SelectTrigger>
            <SelectContent>
              {options.map((source) => (
                <SelectItem key={source.id} value={source.id}>
                  {source.name}
                </SelectItem>
              ))}
              {showFallback ? (
                <SelectItem value={current}>{t('notificationSmtpSourceUnavailable')}</SelectItem>
              ) : null}
            </SelectContent>
          </Select>
          {can('sources.manage') ? <SourceCreateButton /> : null}
        </div>
        {sources.isSuccess && !options.length ? (
          <p className="text-xs text-muted-foreground">{t('notificationSmtpSourceEmpty')}</p>
        ) : null}
      </div>
      <div className="flex flex-col gap-2">
        <label className="text-sm font-medium" htmlFor={recipientsId}>
          {t('notificationSmtpRecipients')}
        </label>
        <Textarea
          id={recipientsId}
          value={text}
          rows={4}
          placeholder={t('notificationSmtpRecipientsPlaceholder')}
          aria-describedby={describedBy}
          onChange={(event) => {
            updateRecipients(event.target.value);
          }}
        />
        <p className="text-xs text-muted-foreground">{t('notificationSmtpRecipientsHint')}</p>
      </div>
    </div>
  );
}

function SmtpSummary({ rule }: Readonly<{ rule: ProcessNotificationRule }>) {
  const t = useText();
  const sources = useSmtpSources(true);
  const current = rule.smtp?.source_id ?? '';
  const source = sources.data?.find((entry) => entry.id === current);
  const addresses = rule.smtp?.recipients ?? [];
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <p className="break-words text-sm">
        <span className="text-muted-foreground">{t('notificationSmtpSource')}: </span>
        {source?.name ?? t('notificationSmtpSourceUnavailable')}
      </p>
      {addresses.length ? (
        <ul className="flex flex-wrap gap-2" aria-label={t('notificationSmtpRecipients')}>
          {addresses.map((address) => (
            <li
              key={address}
              className="max-w-full break-all rounded-md bg-muted px-2 py-1 text-sm"
            >
              {address}
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-sm text-muted-foreground">{t('notificationSmtpNoEmails')}</p>
      )}
    </div>
  );
}

function RuleFields({
  rule,
  onChange,
  readOnly,
}: Readonly<{
  rule: ProcessNotificationRule;
  onChange: (rule: ProcessNotificationRule) => void;
  readOnly: boolean;
}>) {
  const t = useText();
  const id = useId();
  const problem = notificationRuleProblem(rule);
  const channels = selectedNotificationChannels(rule);
  const errorId = `${id}-error`;
  const describedBy = problem && !readOnly ? errorId : undefined;
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <fieldset disabled={readOnly} className="m-0 flex min-w-0 flex-col gap-4 border-0 p-0">
        <legend className="sr-only">{t('notificationRuleFields')}</legend>
        <div className="flex flex-col gap-2">
          <label className="text-sm font-medium" htmlFor={`${id}-event`}>
            {t('notificationEvent')}
          </label>
          <Select
            value={rule.event}
            onValueChange={(event) => {
              if (event === 'run.succeeded' || event === 'run.failed' || event === 'run.canceled')
                onChange({ ...rule, event });
            }}
          >
            <SelectTrigger id={`${id}-event`}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {Object.entries(NOTIFICATION_EVENTS).map(([event, key]) => (
                <SelectItem key={event} value={event}>
                  {t(key)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        <div className="flex flex-col gap-2">
          <label className="text-sm font-medium" htmlFor={`${id}-subject`}>
            {t('notificationSubject')}
          </label>
          <Input
            id={`${id}-subject`}
            value={rule.subject}
            maxLength={320}
            aria-invalid={problem === 'notificationInvalidSubject'}
            aria-describedby={describedBy}
            onChange={(event) => {
              onChange({ ...rule, subject: event.target.value });
            }}
          />
        </div>
        <div className="flex flex-col gap-2">
          <label className="text-sm font-medium" htmlFor={`${id}-body`}>
            {t('notificationBody')}
          </label>
          <Textarea
            id={`${id}-body`}
            value={rule.body}
            maxLength={8000}
            rows={4}
            aria-invalid={problem === 'notificationInvalidBody'}
            aria-describedby={describedBy}
            onChange={(event) => {
              onChange({ ...rule, body: event.target.value });
            }}
          />
        </div>
      </fieldset>
      {readOnly ? (
        <p className="text-sm font-medium text-muted-foreground">
          {channelSummaryText(channels, t)}
        </p>
      ) : (
        <ChannelsEditor
          channels={channels}
          onChange={(next) => {
            const updated: ProcessNotificationRule = { ...rule, channels: [...next] };
            if (next.includes('smtp')) {
              updated.smtp = rule.smtp ?? { source_id: '', recipients: [] };
            } else {
              delete updated.smtp;
            }
            onChange(updated);
          }}
        />
      )}
      {readOnly && channels.includes('portal') ? (
        <PrincipalChips
          ids={rule.recipients?.principal_ids ?? []}
          load={loadNotificationRecipients}
          namespace="notification-recipients"
          labels={recipientLabels(t)}
        />
      ) : null}
      {!readOnly && channels.includes('portal') ? (
        <div className="flex flex-col gap-1">
          <div className="flex items-start gap-2">
            <Checkbox
              id={`${id}-initiator`}
              checked={rule.recipients?.initiator ?? true}
              aria-describedby={describedBy}
              onCheckedChange={(checked) => {
                onChange({
                  ...rule,
                  recipients: {
                    principal_ids: rule.recipients?.principal_ids ?? [],
                    initiator: checked === true,
                  },
                });
              }}
            />
            <label className="text-sm font-medium" htmlFor={`${id}-initiator`}>
              {t('notificationInitiator')}
            </label>
          </div>
          <p className="text-xs text-muted-foreground">{t('notificationInitiatorHint')}</p>
          <PrincipalPicker
            value={rule.recipients?.principal_ids ?? []}
            load={loadNotificationRecipients}
            namespace="notification-recipients"
            labels={recipientLabels(t)}
            onChange={(principalIds) => {
              onChange({
                ...rule,
                recipients: {
                  initiator: rule.recipients?.initiator ?? true,
                  principal_ids: principalIds,
                },
              });
            }}
          />
        </div>
      ) : null}
      {readOnly && channels.includes('smtp') ? <SmtpSummary rule={rule} /> : null}
      {!readOnly && channels.includes('smtp') ? (
        <SmtpDeliveryEditor rule={rule} onChange={onChange} describedBy={describedBy} />
      ) : null}
      {problem && !readOnly ? (
        <p id={errorId} role="alert" className="text-sm text-danger">
          {t(problem)}
        </p>
      ) : null}
      <section
        aria-label={t('notificationPreview')}
        className="flex min-w-0 flex-col gap-2 rounded-md border border-border bg-muted/30 p-4"
      >
        <h4 className="break-words text-sm font-medium">
          {rule.subject || t('notificationNoSubject')}
        </h4>
        <p className="whitespace-pre-wrap break-words text-sm">{rule.body}</p>
      </section>
    </div>
  );
}

function RulesEditor({
  value,
  readOnly,
  onApply,
  onClose,
}: Readonly<{
  value: readonly ProcessNotificationRule[];
  readOnly: boolean;
  onApply: (rules: ProcessNotificationRule[]) => void;
  onClose: () => void;
}>) {
  const t = useText();
  const [rules, setRules] = useState<ProcessNotificationRule[]>(() => structuredClone([...value]));
  const ready = rules.every((rule) => !notificationRuleProblem(rule));
  const closeEditor = () => {
    onClose();
  };
  const applyRules = () => {
    onApply(rules.map((rule) => normalizeNotificationRule(rule)));
  };
  return (
    <div className="flex min-h-0 min-w-0 flex-col gap-4">
      <div className="flex min-h-0 flex-col gap-4 overflow-y-auto pr-1">
        {!rules.length ? (
          <p className="text-sm text-muted-foreground">{t('processNotificationsNoRules')}</p>
        ) : null}
        {rules.map((rule, index) => (
          <section
            key={rule.id}
            className="flex min-w-0 flex-col gap-4 rounded-md border border-border p-4"
          >
            <div className="flex items-center justify-between gap-2">
              <h3 className="text-sm font-semibold">
                {t('processNotificationsRule', { number: index + 1 })}
              </h3>
              {!readOnly ? (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  aria-label={t('processNotificationsRemove', { number: index + 1 })}
                  onClick={() => {
                    setRules((previous) => previous.filter((entry) => entry.id !== rule.id));
                  }}
                >
                  <X className="size-4" aria-hidden="true" />
                </Button>
              ) : null}
            </div>
            <RuleFields
              rule={rule}
              readOnly={readOnly}
              onChange={(updated) => {
                setRules((previous) =>
                  previous.map((entry) => (entry.id === updated.id ? updated : entry)),
                );
              }}
            />
          </section>
        ))}
        {!readOnly ? (
          <Button
            type="button"
            variant="outline"
            disabled={rules.length >= 20}
            onClick={() => {
              setRules((previous) => [
                ...previous,
                {
                  id: nextNotificationRuleId(previous),
                  event: 'run.succeeded',
                  subject: t('notificationDefaultSubject'),
                  body: t('notificationDefaultBody'),
                  recipients: { initiator: true, principal_ids: [] },
                  channels: ['portal'],
                },
              ]);
            }}
          >
            <Plus className="size-4" aria-hidden="true" />
            {t('processNotificationsAdd')}
          </Button>
        ) : null}
        {rules.length >= 20 ? (
          <p className="text-xs text-muted-foreground">{t('notificationRulesLimit')}</p>
        ) : null}
      </div>
      <DialogFooter>
        <Button type="button" variant="outline" onClick={closeEditor}>
          {t(readOnly ? 'close' : 'cancel')}
        </Button>
        {!readOnly ? (
          <Button type="button" disabled={!ready} onClick={applyRules}>
            {t('processNotificationsApply')}
          </Button>
        ) : null}
      </DialogFooter>
    </div>
  );
}

export function ProcessNotifications({
  value = [],
  readOnly,
  onChange,
}: Readonly<{
  value?: readonly ProcessNotificationRule[] | undefined;
  readOnly: boolean;
  onChange: (rules: ProcessNotificationRule[]) => void;
}>) {
  const t = useText();
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button type="button" variant="outline" size="sm">
          <Bell className="size-3.5" aria-hidden="true" />
          {t('processNotificationsCount', { count: value.length })}
        </Button>
      </DialogTrigger>
      <DialogContent className="flex max-h-[90dvh] min-w-0 flex-col overflow-hidden sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t('processNotificationsTitle')}</DialogTitle>
          <DialogDescription>{t('processNotificationsDescription')}</DialogDescription>
        </DialogHeader>
        {open ? (
          <RulesEditor
            value={value}
            readOnly={readOnly}
            onClose={() => {
              setOpen(false);
            }}
            onApply={(rules) => {
              onChange(rules);
              setOpen(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

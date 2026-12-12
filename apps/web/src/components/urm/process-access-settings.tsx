import { useId } from 'react';
import { ArrowDown, ArrowUp, Plus, Trash2 } from 'lucide-react';
import type { Source } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { useSession } from '@/hooks/use-session';
import { useSmtpSources } from '@/hooks/use-smtp-sources';
import { useText, type MessageKey } from '@/i18n/messages';
import {
  newNoticeStage,
  NOTICE_MAX_STAGES,
  type GrantNoticeDraft,
  type GrantNoticePolicyErrors,
  type GrantNoticeStageDraft,
  type GrantNoticeStageErrors,
} from './process-access-settings-model';
import { ErrorState } from './states';

const RECIPIENT_LABELS = {
  holder: 'grantNoticeHolder',
  manager: 'grantNoticeManager',
  addresses: 'grantNoticeAddresses',
} as const satisfies Record<GrantNoticeStageDraft['recipient'], MessageKey>;
const UNIT_LABELS = {
  days: 'grantNoticeDays',
  hours: 'grantNoticeHours',
  minutes: 'grantNoticeMinutes',
  seconds: 'grantNoticeSeconds',
} as const satisfies Record<GrantNoticeStageDraft['unit'], MessageKey>;

function NoticeError({
  error,
  id,
}: Readonly<{ error?: MessageKey | undefined; id?: string | undefined }>) {
  const t = useText();
  return error ? (
    <p id={id} role="alert" className="text-sm text-danger">
      {t(error)}
    </p>
  ) : null;
}

type StageFieldProps = Readonly<{
  stage: GrantNoticeStageDraft;
  errors: GrantNoticeStageErrors;
  disabled: boolean;
  onChange: (patch: Partial<GrantNoticeStageDraft>) => void;
}>;

function StageTimingFields({ stage, errors, disabled, onChange }: StageFieldProps) {
  const t = useText();
  const id = useId();
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <label className="text-sm" htmlFor={id + '-timing'}>
        {t('grantNoticeWhen')}
      </label>
      <Select
        value={stage.timing}
        disabled={disabled}
        onValueChange={(value: GrantNoticeStageDraft['timing']) => {
          onChange({ timing: value });
        }}
      >
        <SelectTrigger id={id + '-timing'} className="w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value="before_expiry">{t('grantNoticeBefore')}</SelectItem>
          <SelectItem value="expired">{t('grantNoticeExpired')}</SelectItem>
        </SelectContent>
      </Select>
      {stage.timing === 'before_expiry' ? (
        <>
          <label className="text-sm" htmlFor={id + '-offset'}>
            {t('grantNoticeOffset')}
          </label>
          <div className="grid min-w-0 grid-cols-2 gap-2">
            <Input
              id={id + '-offset'}
              type="number"
              min={0}
              step="any"
              inputMode="decimal"
              value={Number.isNaN(stage.amount) ? '' : stage.amount}
              aria-invalid={Boolean(errors.timing)}
              aria-describedby={errors.timing ? id + '-error' : undefined}
              onChange={(event) => {
                onChange({
                  amount: event.target.value === '' ? Number.NaN : Number(event.target.value),
                });
              }}
            />
            <Select
              value={stage.unit}
              disabled={disabled}
              onValueChange={(value: GrantNoticeStageDraft['unit']) => {
                onChange({ unit: value });
              }}
            >
              <SelectTrigger aria-label={t('grantNoticeUnit')} className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {Object.entries(UNIT_LABELS).map(([value, label]) => (
                  <SelectItem key={value} value={value}>
                    {t(label)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <NoticeError error={errors.timing} id={id + '-error'} />
          {stage.amount === 0 ? (
            <p className="text-xs text-muted-foreground">{t('grantNoticeZeroOffset')}</p>
          ) : null}
        </>
      ) : null}
    </div>
  );
}

function NoticeTextField({
  label,
  value,
  error,
  multiline = false,
  placeholder,
  onChange,
}: Readonly<{
  label: MessageKey;
  value: string;
  error?: MessageKey | undefined;
  multiline?: boolean;
  placeholder?: string | undefined;
  onChange: (value: string) => void;
}>) {
  const t = useText();
  const id = useId();
  return (
    <label className="flex min-w-0 flex-col gap-2 text-sm" htmlFor={id}>
      {t(label)}
      {multiline ? (
        <Textarea
          id={id}
          rows={3}
          value={value}
          placeholder={placeholder}
          aria-invalid={Boolean(error)}
          aria-describedby={error ? id + '-error' : undefined}
          onChange={(event) => {
            onChange(event.target.value);
          }}
        />
      ) : (
        <Input
          id={id}
          value={value}
          aria-invalid={Boolean(error)}
          aria-describedby={error ? id + '-error' : undefined}
          onChange={(event) => {
            onChange(event.target.value);
          }}
        />
      )}
      <NoticeError error={error} id={id + '-error'} />
    </label>
  );
}

function StageRecipientFields({ stage, errors, disabled, onChange }: StageFieldProps) {
  const t = useText();
  const id = useId();
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <label className="text-sm" htmlFor={id}>
        {t('grantNoticeTo')}
      </label>
      <Select
        value={stage.recipient}
        disabled={disabled}
        onValueChange={(value: GrantNoticeStageDraft['recipient']) => {
          onChange({ recipient: value });
        }}
      >
        <SelectTrigger id={id} className="w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {Object.entries(RECIPIENT_LABELS).map(([value, label]) => (
            <SelectItem key={value} value={value}>
              {t(label)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {stage.recipient === 'addresses' ? (
        <NoticeTextField
          label="notificationSmtpRecipients"
          value={stage.addresses}
          error={errors.recipients}
          multiline
          placeholder={t('notificationSmtpRecipientsPlaceholder')}
          onChange={(addresses) => {
            onChange({ addresses });
          }}
        />
      ) : null}
    </div>
  );
}

function StageTransportField({
  stage,
  errors,
  disabled,
  onChange,
  sources,
  sourceAccess,
}: StageFieldProps & Readonly<{ sources: Source[]; sourceAccess: boolean }>) {
  const t = useText();
  const id = useId();
  const known = sources.some((source) => source.id === stage.sourceId);
  return (
    <label className="flex min-w-0 flex-col gap-2 text-sm" htmlFor={id}>
      {t('notificationSmtpSource')}
      <Select
        value={stage.sourceId}
        disabled={disabled || !sourceAccess}
        onValueChange={(value) => {
          onChange({ sourceId: value });
        }}
      >
        <SelectTrigger
          id={id}
          className="w-full"
          aria-invalid={Boolean(errors.source)}
          aria-describedby={errors.source ? id + '-error' : undefined}
        >
          <SelectValue placeholder={t('notificationSmtpSourcePlaceholder')} />
        </SelectTrigger>
        <SelectContent>
          {sources.map((source) => (
            <SelectItem key={source.id} value={source.id}>
              {source.name}
            </SelectItem>
          ))}
          {stage.sourceId && !known ? (
            <SelectItem value={stage.sourceId}>{t('notificationSmtpSourceUnavailable')}</SelectItem>
          ) : null}
        </SelectContent>
      </Select>
      <NoticeError error={errors.source} id={id + '-error'} />
    </label>
  );
}

function StageFields({
  stage,
  errors,
  sources,
  sourceAccess,
  disabled,
  onChange,
}: Readonly<{
  stage: GrantNoticeStageDraft;
  errors: GrantNoticeStageErrors;
  sources: Source[];
  sourceAccess: boolean;
  disabled: boolean;
  onChange: (stage: GrantNoticeStageDraft) => void;
}>) {
  const change = (patch: Partial<GrantNoticeStageDraft>) => {
    onChange({ ...stage, ...patch });
  };
  const props = { stage, errors, disabled, onChange: change };
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <StageTimingFields {...props} />
      <StageRecipientFields {...props} />
      <StageTransportField {...props} sources={sources} sourceAccess={sourceAccess} />
      <NoticeTextField
        label="notificationSubject"
        value={stage.subject}
        error={errors.subject}
        onChange={(subject) => {
          change({ subject });
        }}
      />
      <NoticeTextField
        label="notificationBody"
        value={stage.body}
        error={errors.body}
        multiline
        onChange={(body) => {
          change({ body });
        }}
      />
    </div>
  );
}

export function ProcessAccessSettings({
  value: draft,
  onChange,
  errors,
  attempted,
  disabled = false,
}: Readonly<{
  value: GrantNoticeDraft;
  onChange: (draft: GrantNoticeDraft) => void;
  errors: GrantNoticePolicyErrors;
  attempted: boolean;
  disabled?: boolean;
}>) {
  const t = useText();
  const { can } = useSession();
  const sources = useSmtpSources(draft.stages.length > 0);
  const move = (index: number, direction: number) => {
    const stages = [...draft.stages];
    const other = stages[index + direction];
    const current = stages[index];
    if (!other || !current) return;
    stages[index] = other;
    stages[index + direction] = current;
    onChange({ stages });
  };
  return (
    <fieldset
      disabled={disabled}
      data-slot="process-access-settings"
      className="flex min-w-0 flex-col gap-4"
    >
      <legend className="text-sm font-medium">{t('accessNoticeTitle')}</legend>
      {!draft.stages.length ? (
        <p className="text-sm text-muted-foreground">{t('accessNoticeNone')}</p>
      ) : null}
      {sources.error ? (
        <ErrorState error={sources.error} onRetry={sources.refetch} compact />
      ) : null}
      {draft.stages.length && sources.isSuccess && !sources.data.length ? (
        <p className="text-xs text-muted-foreground">{t('notificationSmtpSourceEmpty')}</p>
      ) : null}
      <ol className="flex min-w-0 flex-col gap-4">
        {draft.stages.map((stage, index) => (
          <li
            key={stage.id}
            className="flex min-w-0 flex-col gap-4 rounded-md border border-border p-4"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-sm font-medium">{t('grantNoticeStage', { count: index + 1 })}</h3>
              <div className="flex items-center gap-2">
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  disabled={disabled || index === 0}
                  aria-label={t('grantNoticeMoveUp', { count: index + 1 })}
                  onClick={() => {
                    move(index, -1);
                  }}
                >
                  <ArrowUp className="size-4" aria-hidden="true" />
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  disabled={disabled || index === draft.stages.length - 1}
                  aria-label={t('grantNoticeMoveDown', { count: index + 1 })}
                  onClick={() => {
                    move(index, 1);
                  }}
                >
                  <ArrowDown className="size-4" aria-hidden="true" />
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  disabled={disabled}
                  aria-label={t('grantNoticeRemove', { count: index + 1 })}
                  onClick={() => {
                    onChange({ stages: draft.stages.filter((item) => item.id !== stage.id) });
                  }}
                >
                  <Trash2 className="size-4" aria-hidden="true" />
                </Button>
              </div>
            </div>
            <StageFields
              stage={stage}
              sources={sources.data ?? []}
              sourceAccess={can('sources.manage')}
              disabled={disabled}
              errors={attempted ? (errors.stages?.[stage.id] ?? {}) : {}}
              onChange={(value) => {
                onChange({
                  stages: draft.stages.map((item) => (item.id === stage.id ? value : item)),
                });
              }}
            />
          </li>
        ))}
      </ol>
      <NoticeError error={attempted ? errors.policy : undefined} />
      <Button
        type="button"
        variant="outline"
        className="self-start"
        disabled={disabled || draft.stages.length >= NOTICE_MAX_STAGES}
        onClick={() => {
          onChange({ stages: [...draft.stages, newNoticeStage()] });
        }}
      >
        <Plus className="size-4" aria-hidden="true" />
        {t('grantNoticeAdd')}
      </Button>
      <p className="text-xs text-muted-foreground">{t('grantNoticePolicyHint')}</p>
      <p className="text-xs text-muted-foreground">{t('accessReminderTransport')}</p>
    </fieldset>
  );
}

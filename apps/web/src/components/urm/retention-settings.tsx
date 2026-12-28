import { useId, useState, type ReactNode } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, ApiError } from '@/api';
import type { RetentionInput, RetentionPolicy, RetentionPreview } from '@/api/endpoints';
import { useText, type MessageKey } from '@/i18n/messages';
import { formatDateTime } from '@/lib/format';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { IntegerInput } from '@/components/ui/input';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { DataTable } from './data-table';
import { ActionGroup } from './primitives';

interface Draft {
  enabled: boolean;
  payload_days: string;
  log_days: string;
  output_days: string;
}
const fields = ['payload_days', 'log_days', 'output_days'] as const;
const labels = ['retentionPayload', 'retentionLogs', 'retentionOutputs'] as const;
const historyCounts = [
  ['selected_runs', 'retentionHistorySelected'],
  ['cleaned_runs', 'retentionHistoryCleaned'],
  ['failed_runs', 'retentionHistoryFailedCount'],
] as const;
function inputFor(draft: Draft, revision: number): RetentionInput | null {
  const values = fields.map((field) => (draft[field] === '' ? null : Number(draft[field])));
  if (
    values.some(
      (value) => value !== null && (!Number.isInteger(value) || value < 1 || value > 36500),
    )
  )
    return null;
  if (draft.enabled && values.every((value) => value === null)) return null;
  return {
    expected_revision: revision,
    enabled: draft.enabled,
    payload_days: values[0] ?? null,
    log_days: values[1] ?? null,
    output_days: values[2] ?? null,
  };
}

function historyStatusKey(status: 'completed' | 'partial' | 'failed'): MessageKey {
  switch (status) {
    case 'completed':
      return 'retentionCompleted';
    case 'partial':
      return 'retentionPartial';
    default:
      return 'retentionHistoryFailed';
  }
}

function RetentionForm({
  policy,
  reload,
}: Readonly<{ policy: RetentionPolicy; reload: () => void }>) {
  const t = useText();
  const client = useQueryClient();
  const [revision, setRevision] = useState(policy.revision);
  const [draft, setDraft] = useState<Draft>(() => ({
    enabled: policy.enabled,
    payload_days: policy.payload_days?.toString() ?? '',
    log_days: policy.log_days?.toString() ?? '',
    output_days: policy.output_days?.toString() ?? '',
  }));
  const [impact, setImpact] = useState<{ key: string; result: RetentionPreview } | null>(null);
  const [error, setError] = useState<'conflict' | 'failed' | null>(null);
  const [confirm, setConfirm] = useState(false);
  const input = inputFor(draft, revision);
  const key = JSON.stringify(input);
  const currentImpact = impact?.key === key ? impact.result : null;
  const previewRequired = draft.enabled && !currentImpact;
  const previewHintId = useId();
  const preview = useMutation({
    mutationFn: api.previewRetention,
    onMutate: () => {
      setImpact(null);
    },
    onSuccess: (result, body) => {
      if (result.policy_revision === body.expected_revision)
        setImpact({ key: JSON.stringify(body), result });
      else setError('conflict');
    },
    onError: (err) => {
      setImpact(null);
      setError(err instanceof ApiError && err.status === 409 ? 'conflict' : 'failed');
    },
  });
  const save = useMutation({
    mutationFn: api.putRetention,
    onSuccess: (saved) => {
      setRevision(saved.revision);
      setImpact(null);
      setConfirm(false);
      setError(null);
      client.setQueryData(['retention'], saved);
    },
    onError: (err) => {
      setConfirm(false);
      setError(err instanceof ApiError && err.status === 409 ? 'conflict' : 'failed');
    },
  });
  const busy = preview.isPending || save.isPending;
  return (
    <div className="flex flex-col gap-4">
      <p className="text-sm text-muted-foreground">{t('retentionHint')}</p>
      <fieldset disabled={busy} className="flex flex-col gap-4">
        <label
          htmlFor="retention-enabled"
          className="flex w-fit items-center gap-2 text-sm max-md:min-h-11"
        >
          <Checkbox
            id="retention-enabled"
            checked={draft.enabled}
            disabled={busy}
            onCheckedChange={(checked) => {
              setDraft({ ...draft, enabled: checked === true });
              setImpact(null);
            }}
          />
          {t('retentionEnabled')}
        </label>
        <p id="retention-days-hint" className="text-sm text-muted-foreground">
          {t('retentionDaysHint')}
        </p>
        <div className="grid gap-4 sm:grid-cols-3">
          {fields.map((field, index) => {
            const id = `retention-${field}`;
            const label = t(labels[index] ?? 'retentionPayload');
            return (
              <div key={field} className="flex min-w-0 flex-col gap-2 text-sm">
                <label htmlFor={id}>{label}</label>
                <IntegerInput
                  id={id}
                  min={1}
                  max={36500}
                  descriptionId="retention-days-hint"
                  decreaseLabel={t('decreaseNumber', { field: label })}
                  increaseLabel={t('increaseNumber', { field: label })}
                  value={draft[field]}
                  disabled={busy}
                  onValueChange={(value) => {
                    setDraft({ ...draft, [field]: value });
                    setImpact(null);
                  }}
                />
              </div>
            );
          })}
        </div>
        {!input ? (
          <p role="alert" className="text-sm text-danger">
            {t('retentionInvalid')}
          </p>
        ) : null}
        <div id={previewHintId} className="flex flex-col gap-1 text-sm">
          <p className="text-muted-foreground">{t('retentionPreviewHint')}</p>
          {input && previewRequired && !busy && error !== 'conflict' ? (
            <p className="font-medium">{t('retentionPreviewRequired')}</p>
          ) : null}
        </div>
        <ActionGroup>
          <Button
            type="button"
            variant="outline"
            aria-describedby={previewHintId}
            disabled={!input || error === 'conflict'}
            onClick={() => {
              if (input) {
                setError(null);
                preview.mutate(input);
              }
            }}
          >
            {t('retentionPreview')}
          </Button>
          <Button
            type="button"
            disabled={!input || previewRequired || error === 'conflict'}
            onClick={() => {
              if (!input) return;
              if (input.enabled) setConfirm(true);
              else save.mutate(input);
            }}
          >
            {t('retentionSave')}
          </Button>
        </ActionGroup>
      </fieldset>
      {busy ? (
        <output className="block text-sm text-muted-foreground">
          {t(preview.isPending ? 'retentionPreviewPending' : 'retentionSavePending')}
        </output>
      ) : null}
      {currentImpact ? (
        <output className="block text-sm">
          <span className="block">
            {t('retentionImpact', {
              date: formatDateTime(currentImpact.as_of),
              runs: currentImpact.candidate_runs,
              payload: currentImpact.payload_runs,
              logs: currentImpact.log_runs,
              outputs: currentImpact.output_runs,
              limit: currentImpact.batch_limit,
            })}
          </span>
          {currentImpact.has_more ? <span className="block">{t('retentionMore')}</span> : null}
        </output>
      ) : null}
      {error ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-sm text-danger">
          <p>{t(error === 'conflict' ? 'retentionConflict' : 'retentionFailed')}</p>
          {error === 'conflict' ? (
            <Button type="button" variant="outline" onClick={reload}>
              {t('retentionReload')}
            </Button>
          ) : null}
        </div>
      ) : null}
      <Dialog open={confirm} onOpenChange={setConfirm}>
        <DialogContent>
          <DialogTitle>{t('retentionConfirm')}</DialogTitle>
          <DialogDescription>{t('retentionConfirmHint')}</DialogDescription>
          {save.isPending ? <output className="block">{t('retentionSavePending')}</output> : null}
          <Button
            disabled={busy || !input || !currentImpact}
            onClick={() => {
              if (input && currentImpact) save.mutate(input);
            }}
          >
            {t('retentionConfirmAction')}
          </Button>
        </DialogContent>
      </Dialog>
    </div>
  );
}

export function RetentionSettings() {
  const t = useText();
  const [generation, setGeneration] = useState(0);
  const policy = useQuery({ queryKey: ['retention'], queryFn: api.getRetention, retry: false });
  const history = useQuery({
    queryKey: ['retention-history'],
    queryFn: api.getRetentionHistory,
    retry: false,
  });

  let policyContent: ReactNode;
  if (policy.isPending) {
    policyContent = <p>{t('loading')}</p>;
  } else if (policy.isError) {
    policyContent = (
      <div role="alert">
        <p>{t('retentionFailed')}</p>
        <Button
          variant="outline"
          onClick={() => {
            void policy.refetch();
          }}
        >
          {t('retentionReload')}
        </Button>
      </div>
    );
  } else {
    policyContent = (
      <RetentionForm
        key={generation}
        policy={policy.data}
        reload={() => {
          void policy.refetch().then((result) => {
            if (result.isSuccess) setGeneration((value) => value + 1);
          });
        }}
      />
    );
  }

  let historyContent: ReactNode;
  if (history.isError) {
    historyContent = <p role="alert">{t('retentionFailed')}</p>;
  } else if (history.data) {
    historyContent = (
      <>
        {history.data.items.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t('retentionHistoryEmpty')}</p>
        ) : (
          <DataTable
            id="retention-history"
            label={t('retentionHistory')}
            data={history.data.items}
            rowKey={(item) => item.id}
            rowLabel={(item) => formatDateTime(item.finished_at)}
            columns={[
              {
                id: 'finished',
                header: t('columnTime'),
                cell: (item) => formatDateTime(item.finished_at),
              },
              {
                id: 'history',
                header: t('retentionHistoryResult'),
                cell: (item) => (
                  <div className="flex flex-col gap-1">
                    <span className="font-medium text-foreground capitalize">
                      {t(historyStatusKey(item.status))}
                    </span>
                    <dl className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
                      {historyCounts.map(([field, label]) => (
                        <div className="flex items-baseline gap-1" key={field}>
                          <dt>{t(label)}</dt>
                          <dd className="font-medium text-foreground tabular-nums">
                            {item[field]}
                          </dd>
                        </div>
                      ))}
                    </dl>
                  </div>
                ),
              },
            ]}
          />
        )}
        {history.data.has_more ? <p className="text-sm">{t('retentionHistoryMore')}</p> : null}
      </>
    );
  } else {
    historyContent = <p>{t('loading')}</p>;
  }

  return (
    <div className="flex flex-col gap-6">
      {policyContent}
      <section className="flex flex-col gap-2" aria-label={t('retentionHistory')}>
        <h3 className="text-sm font-semibold">{t('retentionHistory')}</h3>
        {historyContent}
      </section>
    </div>
  );
}

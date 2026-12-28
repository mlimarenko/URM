import { createFileRoute } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useState, type ReactNode } from 'react';
import { toast } from 'sonner';
import { Ban, Radio } from 'lucide-react';
import { RowActions } from '@/components/urm/row-actions';
import { api, ApiError, type RunStatus, type RunSummary, type RunStep } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { Mono, Panel, PanelHeader, Pill, StatLabel, type Tone } from '@/components/urm/primitives';
import { Button } from '@/components/ui/button';
import { ErrorState, NoPermission, SkeletonRows } from '@/components/urm/states';
import { RunTimeline } from '@/components/urm/run-timeline';
import { runGraphStatuses } from '@/components/urm/run-timeline-model';
import { ProcessWorkspace } from '@/components/urm/canvas/canvas-workspace';
import { RunDataCleanup } from '@/components/urm/run-data-cleanup';
import { RunDecisions } from '@/components/urm/run-decisions';
import { RunCompensationSummary } from '@/components/urm/run-compensation-summary';
import { compensationSummary } from '@/components/urm/run-compensation-model';
import { RunFormAnswer } from '@/components/forms/run-form-answer';
import { ConfirmDangerous } from '@/components/urm/confirm-dangerous';
import { useSession } from '@/hooks/use-session';
import { formatDateTime, formatDuration } from '@/lib/format';
import { runStatusLabel, workflowTypeLabel } from '@/lib/vocabulary';
import { useLanguage } from '@/i18n/context';
import { translate, documentLanguage, useText, type MessageKey } from '@/i18n/messages';
import { isCurrentProcessGraph } from '@/lib/process-graph';

export const Route = createFileRoute('/runs/$id')({
  head: () => ({
    meta: [
      { title: translate('metaRunTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaRunDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaRunTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaRunOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: RunPage,
});

const STATUS_TONE: Partial<Record<RunStatus, Tone>> = {
  running: 'brand',
  succeeded: 'ok',
  failed: 'danger',
  canceled: 'unknown',
};

function RunHeaderActions({
  detail,
  canCancel,
  onCancel,
}: Readonly<{
  detail: RunSummary;
  canCancel: boolean;
  onCancel: () => void;
}>) {
  const t = useText();
  return (
    <>
      {detail.status === 'running' && detail.cancel_requested_at === null && canCancel ? (
        <RowActions
          label={t('entityActions', { name: detail.template_name ?? t('runTitle') })}
          items={[
            {
              label: t('runCancel'),
              destructive: true,
              onSelect: onCancel,
              icon: <Ban className="size-4" aria-hidden="true" />,
            },
          ]}
        />
      ) : null}
    </>
  );
}

function RunMetrics({
  detail,
  live,
}: Readonly<{
  detail: RunSummary;
  live: 'connecting' | 'open' | 'closed';
}>) {
  const { language } = useLanguage();
  const t = useText();
  return (
    <Panel className="flex flex-wrap items-center gap-x-6 gap-y-3 p-4">
      <div>
        <StatLabel>{t('runState')}</StatLabel>
        <div className="mt-1">
          <Pill tone={STATUS_TONE[detail.status] ?? 'unknown'} pulse={detail.status === 'running'}>
            {runStatusLabel(detail.status, language)}
          </Pill>
        </div>
      </div>
      <div>
        <StatLabel>{t('runMode')}</StatLabel>
        <p className="text-sm">{detail.is_dry_run ? t('runDryRunMode') : t('runRealMode')}</p>
      </div>
      {detail.source_name ? (
        <div>
          <StatLabel>{t('runSource')}</StatLabel>
          <span className="text-sm">{detail.source_name}</span>
        </div>
      ) : null}
      {detail.status === 'running' ? (
        <div className="ml-auto flex items-center gap-1.5">
          <Radio
            className={`size-3.5 ${live === 'open' ? 'animate-pulse text-ok' : 'text-warn'}`}
          />
          <Mono>{live === 'open' ? t('runStreamOpen') : t('runStreamClosed')}</Mono>
        </div>
      ) : null}
      <details className="min-w-0 basis-full border-t border-border pt-2 text-xs text-muted-foreground">
        <summary className="min-h-8 cursor-pointer content-center">
          {t('runTechnicalDetails')}
        </summary>
        <dl className="grid gap-2 [overflow-wrap:anywhere]">
          <div>
            <dt>ID</dt>
            <dd className="font-mono">{detail.id}</dd>
          </div>
          <div>
            <dt>{t('runTemporalWorkflow')}</dt>
            <dd className="font-mono">
              {detail.temporal_workflow_id} / {detail.temporal_run_id}
            </dd>
          </div>
        </dl>
      </details>
    </Panel>
  );
}

function failureAdvice(detail: string | null, t: ReturnType<typeof useText>): string {
  if (detail?.includes('KeycloakUncertainEffect')) return t('runErrorKeycloakUncertain');
  if (detail?.includes('KeycloakReadOnly')) return t('runErrorKeycloakReadOnly');
  if (/Keycloak(?:AccessDenied|AuthenticationFailed|SecretUnavailable)/.test(detail ?? ''))
    return t('runErrorKeycloakCredentials');
  if (detail?.includes('KeycloakNotFound')) return t('runErrorKeycloakNotFound');
  if (detail?.includes('KeycloakConflict')) return t('runErrorKeycloakConflict');
  if (detail?.includes('AccessEffectUncertain')) return t('runErrorAccessUncertain');
  if (detail?.includes('ExecutableIdentityMismatch')) return t('runErrorExecutableMismatch');
  return t('runErrorOpenStep');
}

function cancelNotice(
  status: RunStatus,
  requestedAt: string | null,
): { state: MessageKey; hint: MessageKey } | null {
  if (requestedAt === null) return null;
  if (status === 'running') return { state: 'runCancelRequested', hint: 'runCancelPendingHint' };
  if (status === 'canceled') return { state: 'runCancelStopped', hint: 'runCancelStoppedHint' };
  if (status === 'failed') return { state: 'runCancelFailed', hint: 'runCancelFailedHint' };
  return { state: 'runCancelFinishedFirst', hint: 'runCancelFinishedFirstHint' };
}

function RunAlerts({
  detail,
  steps,
  cleaned,
}: Readonly<{ detail: RunSummary; steps: readonly RunStep[]; cleaned: boolean }>) {
  const t = useText();
  // Ошибку объясняет шаг исполнения: отказ компенсации описывает свой блок.
  const failed =
    steps.find((step) => step.phase === 'execution' && step.status === 'failed') ??
    steps.find((step) => step.status === 'failed');
  const failureDetail = failed?.detail ?? null;
  const advice = failureAdvice(failureDetail, t);
  const notice = cancelNotice(detail.status, detail.cancel_requested_at);
  return (
    <>
      {notice ? (
        <Panel className="p-4">
          <p className="text-sm leading-relaxed">
            {t(notice.state, { date: formatDateTime(detail.cancel_requested_at) })}
            {detail.cancel_requested_by
              ? ` · ${detail.cancel_requested_by.display_name}`
              : ''}. {t(notice.hint)}
          </p>
        </Panel>
      ) : null}
      {detail.error && !cleaned ? (
        <Panel className="border-danger/25 p-4" ariaLabel={t('runError')}>
          <h2 className="text-sm font-semibold text-danger">{t('runError')}</h2>
          {failed ? (
            <p className="mt-2 text-sm font-medium">{t('runErrorStep', { name: failed.name })}</p>
          ) : null}
          <p className="mt-1 text-sm leading-relaxed">{advice}</p>
          <details className="mt-2 min-w-0 text-sm">
            <summary className="min-h-8 cursor-pointer content-center focus-visible:outline-2 focus-visible:outline-ring">
              {t('runTechnicalDetails')}
            </summary>
            {failureDetail ? (
              <p className="mt-2 whitespace-pre-wrap font-mono text-xs [overflow-wrap:anywhere]">
                {failureDetail}
              </p>
            ) : null}
            <p className="mt-2 whitespace-pre-wrap font-mono text-xs [overflow-wrap:anywhere]">
              {detail.error}
            </p>
          </details>
        </Panel>
      ) : null}
    </>
  );
}

function RunGraphPanel({
  runId,
  steps,
  onSelectStepNode,
}: Readonly<{
  runId: string;
  steps: readonly RunStep[];
  onSelectStepNode?: (nodeId: string) => void;
}>) {
  const t = useText();
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const graph = useQuery({
    queryKey: ['run-graph', runId],
    queryFn: () => api.getRunGraph(runId),
    retry: false,
  });
  const absent = graph.error instanceof ApiError && [404, 410].includes(graph.error.status);
  const matchedStep = selectedNodeId
    ? steps.find((step) => step.node_id === selectedNodeId)
    : undefined;
  let content: ReactNode;
  if (graph.isPending) {
    content = <SkeletonRows rows={3} />;
  } else if (absent) {
    const message: MessageKey =
      graph.error instanceof ApiError && graph.error.status === 410
        ? 'runDataCleaned'
        : 'runGraphUnavailable';
    content = <p className="p-4 text-sm text-muted-foreground">{t(message)}</p>;
  } else if (graph.isError) {
    content = <ErrorState error={graph.error} onRetry={graph.refetch} compact />;
  } else if (isCurrentProcessGraph(graph.data.body)) {
    content = (
      <div className="flex flex-col gap-2">
        {matchedStep && onSelectStepNode ? (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border bg-muted/40 px-3 py-2 text-xs">
            <span>{t('runSelectedStepHint', { name: matchedStep.name })}</span>
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={() => {
                onSelectStepNode(matchedStep.node_id);
              }}
            >
              {t('runOpenStepInTimeline')}
            </Button>
          </div>
        ) : null}
        <ProcessWorkspace
          body={graph.data.body}
          readOnly
          statuses={runGraphStatuses(steps)}
          onSelectNode={setSelectedNodeId}
        />
      </div>
    );
  } else {
    content = <p className="p-4 text-sm text-muted-foreground">{t('processInvalidGraphNotice')}</p>;
  }
  return <Panel className="p-4">{content}</Panel>;
}

function RunPage() {
  const { id } = Route.useParams();
  const { can } = useSession();
  const { language } = useLanguage();
  const t = useText();
  const queryClient = useQueryClient();
  const [cancelOpen, setCancelOpen] = useState(false);
  const [locallyCleanedRunId, setLocallyCleanedRunId] = useState<string | null>(null);
  const [live, setLive] = useState<'connecting' | 'open' | 'closed'>('closed');
  const [activeTab, setActiveTab] = useState<'steps' | 'graph'>('steps');
  const [focusedStepNodeId, setFocusedStepNodeId] = useState<string | null>(null);

  const run = useQuery({
    queryKey: ['runs', id],
    queryFn: () => api.getRun(id),
    enabled: can('runs.read'),
  });

  const status = run.data?.run.status;
  const canRead = can('runs.read');

  // Живой поток шагов: SSE, пока запуск выполняется. При обрыве — опрос.
  useEffect(() => {
    if (status !== 'running' || !canRead) return;
    const refresh = () => {
      void queryClient.invalidateQueries({ queryKey: ['runs', id] });
      void queryClient.invalidateQueries({ queryKey: ['run-decisions', id] });
    };
    return api.subscribeRunEvents(id, {
      run: refresh,
      step: refresh,
      status: setLive,
      error: () => {
        void queryClient.invalidateQueries({ queryKey: ['auth', 'me'] });
      },
    });
  }, [status, id, queryClient, canRead]);

  useQuery({
    queryKey: ['runs', id, 'poll'],
    queryFn: async () => {
      await queryClient.invalidateQueries({ queryKey: ['runs', id] });
      return Date.now();
    },
    enabled: status === 'running' && live !== 'open',
    refetchInterval: 2500,
  });

  const cancel = useMutation({
    mutationFn: () => api.cancelRun(id),
    onSuccess: () => {
      toast.success(t('runCancelRequestedToast'));
      setCancelOpen(false);
      void queryClient.invalidateQueries({ queryKey: ['runs', id] });
    },
    onError: (error: ApiError) =>
      toast.error(error.status === 409 ? t('runAlreadyFinished') : error.message),
  });

  if (!can('runs.read')) {
    return (
      <AppShell title={t('runTitle')}>
        <NoPermission permission="runs.read" />
      </AppShell>
    );
  }

  if (run.isPending) {
    return (
      <AppShell title={t('runTitle')}>
        <Panel>
          <SkeletonRows rows={6} />
        </Panel>
      </AppShell>
    );
  }

  if (run.error) {
    return (
      <AppShell title={t('runTitle')}>
        <Panel>
          <ErrorState error={run.error} onRetry={run.refetch} />
        </Panel>
      </AppShell>
    );
  }

  const detail = run.data.run;
  const cleaned = !!detail.payload_cleaned_at || locallyCleanedRunId === id;
  const compensation = compensationSummary(run.data.steps, detail.status);
  const hasGraphTab =
    !cleaned && Boolean(detail.template_run_request_id) && can('templates.publish');
  const currentTab = hasGraphTab ? activeTab : 'steps';

  return (
    <AppShell
      backTo="/runs"
      title={<>{detail.template_name ?? workflowTypeLabel(detail.workflow_type, language)}</>}
      subtitle={t('runStarted', {
        date: formatDateTime(detail.started_at),
        duration: formatDuration(detail.started_at, detail.finished_at),
      })}
      actions={
        <>
          <RunHeaderActions
            detail={detail}
            canCancel={can('runs.cancel')}
            onCancel={() => {
              setCancelOpen(true);
            }}
          />
          <RunDataCleanup
            key={id}
            run={detail}
            cleaned={cleaned}
            onCleaned={() => {
              setLocallyCleanedRunId(id);
            }}
          />
        </>
      }
    >
      <RunMetrics detail={detail} live={live} />
      <RunAlerts detail={detail} steps={run.data.steps} cleaned={cleaned} />
      {detail.cancel_requested_at !== null ||
      run.data.steps.some((step) => step.phase === 'compensation') ||
      ((detail.status === 'failed' || detail.status === 'canceled') &&
        compensation.entries.length > 0) ? (
        <RunCompensationSummary summary={compensation} runStatus={detail.status} />
      ) : null}
      {!cleaned ? (
        <RunDecisions
          key={`decisions:${id}`}
          runId={id}
          canDecide={can('runs.decide')}
          active={detail.status === 'running' && detail.cancel_requested_at === null}
        />
      ) : null}
      {!cleaned
        ? run.data.steps.map((step) =>
            step.form_wait_id ? (
              <RunFormAnswer
                key={`form:${id}/${step.form_wait_id}`}
                runId={id}
                waitId={step.form_wait_id}
                name={step.name}
                active={
                  detail.status === 'running' &&
                  detail.cancel_requested_at === null &&
                  step.status === 'running'
                }
                accepted={step.status === 'succeeded'}
              />
            ) : null,
          )
        : null}
      {cleaned ? (
        <Panel className="flex flex-col gap-2 p-4">
          <output className="text-sm">{t('runDataCleaned')}</output>
          {detail.payload_cleaned_at ? (
            <p className="text-xs text-muted-foreground">
              {t('runDataCleanedAt', { date: formatDateTime(detail.payload_cleaned_at) })}
            </p>
          ) : null}
        </Panel>
      ) : null}

      {hasGraphTab ? (
        <div className="flex flex-col gap-3">
          <div
            role="tablist"
            tabIndex={-1}
            aria-label={t('runGraphTitle')}
            className="flex flex-wrap gap-x-5 border-b border-border"
            onKeyDown={(event) => {
              let next: 'steps' | 'graph' | undefined;
              if (event.key === 'Home') next = 'steps';
              else if (event.key === 'End') next = 'graph';
              else if (event.key === 'ArrowRight' || event.key === 'ArrowLeft') {
                next = currentTab === 'steps' ? 'graph' : 'steps';
              }
              if (!next) return;
              event.preventDefault();
              setActiveTab(next);
              document.getElementById(`run-tab-${next}`)?.focus();
            }}
          >
            {(
              [
                { id: 'steps', label: t('runStepsTab') },
                { id: 'graph', label: t('runGraphTab') },
              ] as const
            ).map((item) => {
              const selected = currentTab === item.id;
              return (
                <button
                  key={item.id}
                  id={`run-tab-${item.id}`}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  aria-controls={`run-panel-${item.id}`}
                  tabIndex={selected ? 0 : -1}
                  className={`-mb-px border-b-2 py-2 text-sm transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring max-sm:min-h-11 ${
                    selected
                      ? 'border-primary font-medium text-foreground'
                      : 'border-transparent text-muted-foreground hover:text-foreground'
                  }`}
                  onClick={() => {
                    setActiveTab(item.id);
                  }}
                >
                  {item.label}
                </button>
              );
            })}
          </div>
          <div
            role="tabpanel"
            id="run-panel-steps"
            aria-labelledby="run-tab-steps"
            hidden={currentTab !== 'steps'}
          >
            <Panel>
              <PanelHeader title={t('runStepsTitle')} />
              <RunTimeline
                runId={id}
                runStatus={run.data.run.status}
                steps={run.data.steps}
                cleaned={cleaned}
                selectedNodeId={focusedStepNodeId}
              />
            </Panel>
          </div>
          <div
            role="tabpanel"
            id="run-panel-graph"
            aria-labelledby="run-tab-graph"
            hidden={currentTab !== 'graph'}
          >
            <RunGraphPanel
              key={`graph:${id}`}
              runId={id}
              steps={run.data.steps}
              onSelectStepNode={(nodeId) => {
                setFocusedStepNodeId(nodeId);
                setActiveTab('steps');
              }}
            />
          </div>
        </div>
      ) : (
        <Panel>
          <PanelHeader title={t('runStepsTitle')} />
          <RunTimeline
            runId={id}
            runStatus={run.data.run.status}
            steps={run.data.steps}
            cleaned={cleaned}
          />
        </Panel>
      )}

      <ConfirmDangerous
        open={cancelOpen}
        onOpenChange={setCancelOpen}
        title={t('runCancelConfirmTitle')}
        description={t('runCancelConfirmDescription')}
        confirmWord={t('runCancelConfirmWord')}
        confirmLabel={t('runCancelConfirmLabel')}
        pending={cancel.isPending}
        consequences={[
          t('runCancelConsequence1'),
          t('runCancelConsequence2'),
          t('runCancelConsequence3'),
          t('runCancelConsequence4'),
        ]}
        onConfirm={() => {
          cancel.mutate();
        }}
      />
    </AppShell>
  );
}

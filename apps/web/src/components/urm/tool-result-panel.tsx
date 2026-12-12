import { useEffect, useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query';
import { Download } from 'lucide-react';
import {
  api,
  ApiError,
  type RunStatus,
  type RunToolResultPage,
  type RunToolResultSummary,
} from '@/api';
import { Button } from '@/components/ui/button';
import { useSession } from '@/hooks/use-session';
import { useText, type MessageKey } from '@/i18n/messages';
import { formatDateTime } from '@/lib/format';
import { ConfirmDangerous } from './confirm-dangerous';
import { Pill, type Tone } from './primitives';
import { ErrorState, SkeletonRows } from './states';

const OUTCOME_LABEL: Record<RunToolResultSummary['outcome'], MessageKey> = {
  completed: 'toolCompleted',
  timed_out: 'toolTimedOut',
  canceled: 'toolCanceled',
  launch_failed: 'toolLaunchFailed',
};

type Artifact = RunToolResultSummary['artifacts'][number];
type DownloadSelection = 'stdout' | 'stderr' | number;
const ARTIFACT_REASON: Record<Extract<Artifact, { state: 'unavailable' }>['reason'], MessageKey> = {
  not_found: 'artifactNotFound',
  not_regular: 'artifactNotRegular',
  too_large: 'artifactTooLarge',
  read_failed: 'artifactReadFailed',
  sensitive_content: 'artifactSensitive',
  attempt_limit: 'artifactAttemptLimit',
  not_captured: 'artifactNotCaptured',
};

export interface ToolResultPanelProps {
  runId: string;
  runStatus: RunStatus;
  /** UUID that owns this step; requests address the step by it, never by name. */
  stepId: string;
  /** Display label only: shown in the confirmation, never used to address a request. */
  stepName: string;
  attempt: number;
}

function ToolResults({
  query,
  accessDenied,
  cleaned,
  downloading,
  onDownload,
}: Readonly<{
  query: UseQueryResult<RunToolResultPage>;
  accessDenied: boolean;
  cleaned: boolean;
  downloading: boolean;
  onDownload: (row: RunToolResultSummary, selected: DownloadSelection) => void;
}>) {
  const t = useText();
  if (accessDenied)
    return (
      <p role="alert" className="text-xs text-danger">
        {t('apiAccessDenied')}
      </p>
    );
  if (query.isPending) return <SkeletonRows rows={2} />;
  if (query.isError) return <ErrorState compact error={query.error} onRetry={query.refetch} />;
  if (cleaned)
    return (
      <output className="block text-xs text-muted-foreground">{t('toolResultsCleaned')}</output>
    );
  if (!query.data.items.length)
    return <p className="text-xs text-muted-foreground">{t('toolResultsEmpty')}</p>;
  return (
    <ul className="flex min-w-0 flex-col gap-2">
      {query.data.items.map((row) => (
        <ToolResultRow
          key={row.invocation}
          row={row}
          downloading={downloading}
          onDownload={(stream) => {
            onDownload(row, stream);
          }}
        />
      ))}
    </ul>
  );
}

/** Bounded metadata only; output is fetched on download, never through Temporal. */
export function ToolResultPanel({
  runId,
  runStatus,
  stepId,
  stepName,
  attempt,
}: Readonly<ToolResultPanelProps>) {
  const t = useText();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [downloadError, setDownloadError] = useState<number | null>(null);
  const [downloading, setDownloading] = useState(false);
  const [locallyCleaned, setLocallyCleaned] = useState(false);
  const activeDownload = useRef<AbortController | null>(null);
  const finished = ['succeeded', 'failed', 'canceled'].includes(runStatus);
  const wasFinished = useRef(finished);
  const canRead = can('runs.read');
  const canCleanup = can('runs.tools.cleanup');
  const queryKey = ['run-step-tools', runId, stepId, attempt];
  const query = useQuery({
    queryKey,
    queryFn: ({ signal }) => api.getRunToolResults(runId, stepId, { attempt }, signal),
    enabled: canRead,
    retry: false,
    refetchInterval: (state) => (!finished && !state.state.data?.cleaned_at ? 2500 : false),
  });
  const { refetch } = query;
  useEffect(() => {
    // The run's terminal event can arrive after the last polling response.
    if (finished && !wasFinished.current && canRead) void refetch();
    wasFinished.current = finished;
  }, [finished, canRead, refetch]);

  const cleanup = useMutation({
    mutationFn: () => api.cleanupRunToolResults(runId, stepId, { attempt }),
    onSuccess: async () => {
      setConfirmOpen(false);
      setDownloadError(null);
      // Remove cached metadata immediately, including on other mounted views.
      setLocallyCleaned(true);
      queryClient.setQueryData<RunToolResultPage>(queryKey, (previous) => {
        return previous ? { ...previous, items: [] } : undefined;
      });
      await queryClient.invalidateQueries({ queryKey });
    },
  });

  const accessDenied =
    !canRead ||
    [query.error, cleanup.error].some(
      (error) => error instanceof ApiError && [401, 403].includes(error.status),
    ) ||
    downloadError === 401 ||
    downloadError === 403;
  const cleaned = !!query.data?.cleaned_at || locallyCleaned;
  useEffect(() => {
    if (accessDenied || cleaned) activeDownload.current?.abort();
    return () => {
      activeDownload.current?.abort();
    };
  }, [accessDenied, cleaned, runId, stepId, attempt]);

  const download = async (row: RunToolResultSummary, selected: DownloadSelection) => {
    if (accessDenied || cleaned) return;
    const controller = new AbortController();
    activeDownload.current?.abort();
    activeDownload.current = controller;
    setDownloading(true);
    setDownloadError(null);
    try {
      const blob =
        typeof selected === 'number'
          ? await api.downloadRunToolArtifact(
              runId,
              stepId,
              row.invocation,
              selected,
              { attempt },
              controller.signal,
            )
          : await api.downloadRunToolOutput(
              runId,
              stepId,
              row.invocation,
              {
                attempt,
                stream: selected,
              },
              controller.signal,
            );
      // A response begun before cleanup may already contain bytes. Do not
      // trigger a download after the owning view closes or loses access.
      if (controller.signal.aborted) return;
      const url = URL.createObjectURL(blob);
      const link = document.createElement('a');
      link.href = url;
      link.download =
        typeof selected === 'number'
          ? `tool-artifact-${runId}-a${String(attempt)}-i${String(row.invocation)}-${String(selected)}.bin`
          : `urm-${runId}-a${String(attempt)}-i${String(row.invocation)}-${selected}.txt`;
      link.click();
      URL.revokeObjectURL(url);
    } catch (error) {
      if (controller.signal.aborted) return;
      setDownloadError(error instanceof ApiError ? error.status : 0);
      if (error instanceof ApiError && error.status === 410) {
        setLocallyCleaned(true);
        queryClient.setQueryData<RunToolResultPage>(queryKey, (previous) => {
          return previous ? { ...previous, items: [] } : undefined;
        });
        await queryClient.invalidateQueries({ queryKey });
      }
    } finally {
      if (activeDownload.current === controller) {
        activeDownload.current = null;
        setDownloading(false);
      }
    }
  };

  return (
    <section
      className="mt-2 flex min-w-0 flex-col gap-2 rounded-md border border-border p-2"
      data-slot="tool-results"
      aria-label={t('toolResultsTitle')}
    >
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-sm font-semibold">{t('toolResultsTitle')}</h3>
        <Button
          variant="ghost"
          size="sm"
          disabled={!canRead || query.isFetching}
          onClick={() => {
            void query.refetch().then((response) => {
              if (!response.isError) setDownloadError(null);
            });
          }}
        >
          {t('toolResultsRefresh')}
        </Button>
      </div>
      <ToolResults
        query={query}
        accessDenied={accessDenied}
        cleaned={cleaned}
        downloading={downloading}
        onDownload={(row, stream) => {
          void download(row, stream);
        }}
      />
      {!accessDenied && downloadError !== null && downloadError !== 410 ? (
        <p role="alert" className="text-xs text-danger">
          {t('toolDownloadError')}
        </p>
      ) : null}
      {!accessDenied && cleanup.isError ? (
        <p role="alert" className="text-xs text-danger">
          {t('toolCleanupError')}
        </p>
      ) : null}
      <p className="text-sm leading-relaxed text-muted-foreground">{t('toolResultsRetention')}</p>
      {canCleanup && !accessDenied && !cleaned && !!query.data?.items.length ? (
        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="destructive"
            disabled={!finished || downloading || cleanup.isPending}
            onClick={() => {
              cleanup.reset();
              setConfirmOpen(true);
            }}
          >
            {t('toolCleanupAction')}
          </Button>
          {!finished ? (
            <span className="text-xs text-muted-foreground">{t('toolCleanupRunning')}</span>
          ) : null}
        </div>
      ) : null}
      <ConfirmDangerous
        open={confirmOpen && canCleanup && finished && !accessDenied && !cleaned}
        onOpenChange={setConfirmOpen}
        title={t('toolCleanupAction')}
        description={t('toolCleanupDescription', { run: runId, step: stepName, attempt })}
        confirmWord={runId}
        confirmLabel={t('toolCleanupAction')}
        consequences={[t('toolCleanupConsequence'), t('toolCleanupFence'), t('toolCleanupScope')]}
        pending={cleanup.isPending}
        onConfirm={() => {
          if (canCleanup && finished && !accessDenied && !cleaned) cleanup.mutate();
        }}
      />
    </section>
  );
}

function ToolResultRow({
  row,
  downloading,
  onDownload,
}: Readonly<{
  row: RunToolResultSummary;
  downloading: boolean;
  onDownload: (selected: DownloadSelection) => void;
}>) {
  const t = useText();
  const tone = outcomeTone(row);
  return (
    <li
      className="flex min-w-0 flex-col gap-1.5 rounded-md bg-muted/30 p-2"
      data-slot="tool-result"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <span className="min-w-0 break-all font-mono text-sm">{row.tool}</span>
        <span className="text-sm text-muted-foreground">
          {t('toolInvocation', { n: row.invocation })}
        </span>
        <Pill tone={tone}>
          {t(
            row.outcome === 'completed' && typeof row.exit_code === 'number' && row.exit_code !== 0
              ? 'toolExitedFailure'
              : OUTCOME_LABEL[row.outcome],
          )}
        </Pill>
        {row.exit_code !== null && row.exit_code !== undefined ? (
          <span className="text-xs">{t('toolExitCode', { code: row.exit_code })}</span>
        ) : null}
      </div>
      <p className="break-words text-sm text-muted-foreground">
        {row.provider ? `${row.provider} · ` : ''}
        {formatDateTime(row.finished_at)}
      </p>
      <div className="flex flex-wrap items-center gap-2">
        {(['stdout', 'stderr'] as const).map((stream) => (
          <Button
            key={stream}
            size="sm"
            variant="outline"
            disabled={downloading || row.redaction_gap}
            onClick={() => {
              onDownload(stream);
            }}
          >
            <Download aria-hidden="true" />{' '}
            {t(stream === 'stdout' ? 'toolStdoutDownload' : 'toolStderrDownload')}
            <span className="text-muted-foreground">
              {t('toolOutputBytes', { n: row[`${stream}_bytes`] })}
            </span>
          </Button>
        ))}
      </div>
      {row.stdout_truncated || row.stderr_truncated ? (
        <p className="text-xs text-warn">{t('toolOutputTruncated')}</p>
      ) : null}
      {row.stdout_line_split || row.stderr_line_split ? (
        <p className="text-[11px] text-muted-foreground">{t('toolLineSplit')}</p>
      ) : null}
      {row.redaction_gap ? <p className="text-xs text-danger">{t('toolRedactionGap')}</p> : null}
      {row.capture_errors.length ? (
        <p className="text-xs text-warn">
          {t('toolCaptureErrors', { n: row.capture_errors.length })}
        </p>
      ) : null}
      {row.artifacts.length ? (
        <ul className="flex min-w-0 flex-col gap-2" aria-label={t('toolArtifacts')}>
          {row.artifacts.map((artifact) => (
            <li
              key={artifact.ordinal}
              className="flex min-w-0 flex-col gap-1"
              data-slot="tool-artifact"
            >
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <bdi className="min-w-0 break-all text-xs">{artifact.name}</bdi>
                {artifact.state === 'captured' ? (
                  <>
                    <span className="text-xs text-muted-foreground">
                      {t('toolOutputBytes', { n: artifact.bytes })}
                    </span>
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={downloading}
                      aria-label={t('artifactDownloadNamed', { name: artifact.name })}
                      onClick={() => {
                        onDownload(artifact.ordinal);
                      }}
                    >
                      <Download aria-hidden="true" />
                      {t('artifactDownload')}
                    </Button>
                  </>
                ) : (
                  <span className="text-xs text-warn">{t(ARTIFACT_REASON[artifact.reason])}</span>
                )}
              </div>
              {artifact.state === 'captured' ? (
                <details className="min-w-0 text-[11px] text-muted-foreground">
                  <summary className="cursor-pointer focus-visible:outline focus-visible:outline-ring">
                    SHA-256
                  </summary>
                  <code className="break-all">{artifact.sha256}</code>
                </details>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}
    </li>
  );
}

function outcomeTone(row: RunToolResultSummary): Tone {
  if (row.outcome === 'completed' && row.exit_code === 0) return 'ok';
  return row.outcome === 'canceled' ? 'unknown' : 'danger';
}

import { RowActionBar } from '@/components/urm/row-actions';
import { ChevronRight, Clock, Play, Send, Pause, Trash2 } from 'lucide-react';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Button } from '@/components/ui/button';
import { createFileRoute, Link, useNavigate } from '@tanstack/react-router';
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useCallback, useRef, useState, type ReactNode } from 'react';
import { toast } from 'sonner';
import {
  api,
  ApiError,
  ApiValidationError,
  type ProcessBody,
  type RunStatus,
  type RunSummary,
  type Schedule,
  type Template,
  type Violation,
} from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { Mono, Panel, Pill, type Tone } from '@/components/urm/primitives';
import { ErrorState, NoPermission, QueryBoundary, SkeletonRows } from '@/components/urm/states';
import { ProcessWorkspace } from '@/components/urm/canvas/canvas-workspace';
import { ProcessLaunchDialog } from '@/components/urm/process-launch-dialog';
import { ProcessPins } from '@/components/urm/process-pins';
import { useSession } from '@/hooks/use-session';
import { formatDateTime, formatInterval } from '@/lib/format';
import { runStatusLabel } from '@/lib/vocabulary';
import { translate, documentLanguage, useText } from '@/i18n/messages';
import { useLanguage, type Language } from '@/i18n/context';
import { isCurrentProcessGraph } from '@/lib/process-graph';
import { DEFAULT_PAGE_SIZE } from '@/lib/pagination';
import { serverColumnFilters, validateTableSearch, type TableFilters } from '@/lib/table-filters';

export const Route = createFileRoute('/processes/$name')({
  validateSearch: validateTableSearch,
  head: () => ({
    meta: [
      { title: translate('metaProcessTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaProcessDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaProcessTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaProcessOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: ProcessPage,
});

function ProcessActions({
  published,
  canPublish,
  publishHint,
  pending,
  canStart,
  onPublish,
  onRun,
}: Readonly<{
  published: boolean;
  canPublish: boolean;
  publishHint?: string | undefined;
  pending: boolean;
  canStart: boolean;
  onPublish: () => void;
  onRun: () => void;
}>) {
  const t = useText();
  return (
    <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2">
      {!published ? (
        <Button
          variant="outline"
          disabled={!canPublish || pending}
          title={!canPublish && publishHint ? publishHint : undefined}
          onClick={onPublish}
        >
          <Send className="size-3.5" /> {t('processPublish')}
        </Button>
      ) : null}
      {canStart ? (
        <Button disabled={pending} onClick={onRun}>
          <Play className="size-3.5" /> {t('processRun')}
        </Button>
      ) : null}
    </div>
  );
}

/** Native disclosures hide secondary content without unmounting in-progress forms. */
function ProcessDisclosure({ title, children }: Readonly<{ title: string; children: ReactNode }>) {
  return (
    <details className="group/disclosure min-w-0 rounded-md border border-border bg-card">
      <summary className="flex cursor-pointer list-none items-center gap-2 rounded-md px-3.5 py-2.5 text-sm font-medium focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring [&::-webkit-details-marker]:hidden">
        <ChevronRight
          className="size-4 shrink-0 text-muted-foreground motion-safe:transition-transform group-open/disclosure:rotate-90"
          aria-hidden="true"
        />
        {title}
      </summary>
      <div className="border-t border-border p-2.5">{children}</div>
    </details>
  );
}

function buildScheduleColumns({
  t,
  language,
  onToggle,
  onDelete,
}: Readonly<{
  t: ReturnType<typeof useText>;
  language: Language;
  onToggle: (schedule: Schedule) => void;
  onDelete: (schedule: Schedule) => void;
}>): DataColumn<Schedule>[] {
  return [
    {
      id: 'period',
      header: t('processPeriod'),
      required: true,
      className: 'whitespace-nowrap',
      getFilterValue: (schedule) => formatInterval(schedule.every_seconds),
      filter: { kind: 'text' },
      cell: (schedule) => <Mono>{formatInterval(schedule.every_seconds)}</Mono>,
    },
    {
      id: 'state',
      header: t('reportsState'),
      required: true,
      className: 'whitespace-nowrap',
      getFilterValue: (schedule) => (schedule.enabled ? 'enabled' : 'disabled'),
      filter: {
        kind: 'select',
        options: [
          { value: 'enabled', label: t('processEnabled') },
          { value: 'disabled', label: t('processDisabled') },
        ],
      },
      cell: (schedule) => (
        <Pill tone={schedule.enabled ? 'ok' : 'unknown'}>
          {schedule.enabled ? t('processEnabled') : t('processDisabled')}
        </Pill>
      ),
    },
    {
      id: 'lastRun',
      header: t('runTitle'),
      required: true,
      getFilterValue: (schedule) => schedule.last_run?.status ?? 'never',
      filter: {
        kind: 'select',
        options: [
          { value: 'never', label: t('processNeverRun') },
          ...(['running', 'succeeded', 'failed', 'canceled'] as const).map((status) => ({
            value: status,
            label: runStatusLabel(status, language),
          })),
        ],
      },
      cell: (schedule) =>
        schedule.last_run ? (
          <Link
            to="/runs/$id"
            params={{ id: schedule.last_run.id }}
            className="text-xs text-primary hover:underline"
          >
            {t('processLastRun', { status: runStatusLabel(schedule.last_run.status, language) })}
          </Link>
        ) : (
          <Mono>{t('processNeverRun')}</Mono>
        ),
    },
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (schedule) => (
        <RowActionBar
          menuLabel={t('entityActions', { name: formatInterval(schedule.every_seconds) })}
          inline={[
            {
              id: 'toggle',
              label: schedule.enabled ? t('processDisable') : t('processEnable'),
              icon: schedule.enabled ? <Pause /> : <Play />,
              onSelect: () => {
                onToggle(schedule);
              },
            },
            {
              id: 'delete',
              label: t('delete'),
              icon: <Trash2 />,
              destructive: true,
              onSelect: () => {
                onDelete(schedule);
              },
            },
          ]}
        />
      ),
    },
  ];
}

function buildProcessRunColumns({
  t,
  language,
}: Readonly<{ t: ReturnType<typeof useText>; language: Language }>): DataColumn<RunSummary>[] {
  return [
    {
      id: 'status',
      header: t('columnStatus'),
      required: true,
      filter: {
        kind: 'select',
        options: (['running', 'failed', 'succeeded', 'canceled'] as const).map((status) => ({
          value: status,
          label: runStatusLabel(status, language),
        })),
      },
      className: 'whitespace-nowrap',
      cell: (run) => (
        <Pill tone={RUN_TONES[run.status]}>{runStatusLabel(run.status, language)}</Pill>
      ),
    },
    {
      id: 'started',
      header: t('columnTime'),
      required: true,
      filter: { kind: 'date' },
      className: 'whitespace-nowrap tabular-nums',
      cell: (run) => (
        <Link
          to="/runs/$id"
          params={{ id: run.id }}
          className="hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
        >
          <Mono>{formatDateTime(run.started_at)}</Mono>
        </Link>
      ),
    },
    {
      id: 'mode',
      header: t('runMode'),
      filter: {
        kind: 'select',
        options: [
          { value: 'dry_run', label: t('dryRunPill') },
          { value: 'live', label: t('runRealMode') },
        ],
      },
      className: 'whitespace-nowrap',
      cell: (run) =>
        run.is_dry_run ? <Pill tone="neutral">{t('dryRunPill')}</Pill> : <Mono>—</Mono>,
    },
  ];
}

function SchedulesPanel({ name, canCreate }: Readonly<{ name: string; canCreate: boolean }>) {
  const t = useText();
  const [scheduleSeconds, setScheduleSeconds] = useState(86400);
  const [createOpen, setCreateOpen] = useState(false);
  const [filters, setFilters] = useState<TableFilters>({});
  const schedules = useQuery({
    queryKey: ['templates', name, 'schedules'],
    queryFn: () => api.listSchedules(name),
  });
  const toggle = useMutation({
    mutationFn: ({ id, enabled }: { id: string; enabled: boolean }) =>
      api.toggleSchedule(name, id, enabled),
    onSuccess: () => {
      void schedules.refetch();
    },
    onError: (error: ApiError) => toast.error(error.message),
  });
  const remove = useMutation({
    mutationFn: (id: string) => api.deleteSchedule(name, id),
    onSuccess: () => {
      toast.success(t('processScheduleRemoved'));
      void schedules.refetch();
    },
    onError: (error: ApiError) => toast.error(error.message),
  });
  const { language } = useLanguage();
  const columns = buildScheduleColumns({
    t,
    language,
    onToggle: (schedule) => {
      toggle.mutate({ id: schedule.id, enabled: !schedule.enabled });
    },
    onDelete: (schedule) => {
      remove.mutate(schedule.id);
    },
  });
  return (
    <div className="flex min-w-0 flex-col gap-4 px-2">
      {canCreate ? (
        <div className="flex flex-wrap items-center gap-2">
          <Select
            value={String(scheduleSeconds)}
            onValueChange={(value) => {
              setScheduleSeconds(Number(value));
            }}
          >
            <SelectTrigger aria-label={t('processPeriod')} className="min-w-36">
              <SelectValue placeholder={t('processPeriod')} />
            </SelectTrigger>
            <SelectContent>
              {[3600, 21600, 86400, 604800].map((value) => (
                <SelectItem key={value} value={String(value)}>
                  {formatInterval(value)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              setCreateOpen(true);
            }}
          >
            <Clock className="size-3.5" /> {t('processAddSchedule')}
          </Button>
        </div>
      ) : null}
      <QueryBoundary query={schedules} rows={2}>
        {(items) =>
          items.length === 0 ? (
            <p className="px-5 pb-5 text-xs text-muted-foreground">{t('processNoSchedules')}</p>
          ) : (
            <DataTable
              id="process-schedules"
              label={t('processSchedulesTitle')}
              columns={columns}
              data={items}
              rowKey={(schedule) => schedule.id}
              rowLabel={(schedule) => formatInterval(schedule.every_seconds)}
              columnFilters={filters}
              onColumnFiltersChange={setFilters}
            />
          )
        }
      </QueryBoundary>
      <ProcessLaunchDialog
        name={name}
        intent={{ kind: 'schedule', everySeconds: scheduleSeconds }}
        open={createOpen}
        onOpenChange={setCreateOpen}
      />
    </div>
  );
}

const RUN_TONES: Record<RunStatus, Tone> = {
  succeeded: 'ok',
  failed: 'danger',
  running: 'brand',
  canceled: 'unknown',
};

function ProcessRunsPanel({ name, canRead }: Readonly<{ name: string; canRead: boolean }>) {
  const t = useText();
  const { language } = useLanguage();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const filters = search.filters;
  const runs = useQuery({
    queryKey: ['runs', { template: name, page, pageSize, filters }],
    queryFn: () =>
      api.listRuns({
        workflow_type: 'urm.run-template',
        template_name: name,
        filters,
        limit: pageSize,
        offset: (page - 1) * pageSize,
      }),
    enabled: canRead,
    placeholderData: keepPreviousData,
  });
  const items = runs.data?.items ?? [];
  const columns = buildProcessRunColumns({ t, language });
  let content: ReactNode;
  if (!canRead)
    content = <p className="px-5 pb-5 text-xs text-unknown">{t('processNeedRunsRead')}</p>;
  else if (runs.isPending) content = <SkeletonRows rows={2} />;
  else if (runs.error) content = <ErrorState error={runs.error} onRetry={runs.refetch} compact />;
  else
    content = (
      <DataTable
        id="process-runs"
        label={t('processRunsTitle')}
        columns={columns}
        data={items}
        rowKey={(run) => run.id}
        rowLabel={(run) => formatDateTime(run.started_at)}
        emptyState={<p className="px-5 pb-5 text-xs text-muted-foreground">{t('processNoRuns')}</p>}
        {...serverColumnFilters(search, navigate)}
        pagination={{
          page,
          pageSize,
          total: runs.data.total,
          onPageChange: (next) => {
            void navigate({ search: { ...search, page: next } });
          },
          onPageSizeChange: (size) => {
            void navigate({ search: { ...search, page: undefined, pageSize: size } });
          },
        }}
      />
    );
  return <div className="flex min-w-0 flex-col gap-2">{content}</div>;
}

function showProcessError(
  error: Error,
  invalidMessage: string,
  onViolations: (violations: Violation[]) => void,
  conflictMessage?: string,
) {
  if (error instanceof ApiValidationError) {
    onViolations(error.violations);
    toast.error(invalidMessage);
  } else if (conflictMessage && error instanceof ApiError && error.status === 409) {
    toast.error(conflictMessage);
  } else {
    toast.error(invalidMessage);
  }
}

function processWorkspacePolicy(data: Template | undefined, dirty: boolean, canRun: boolean) {
  const compatible = isCurrentProcessGraph(data?.body);
  const currentRunnable = Boolean(data?.published && compatible && !dirty);
  return {
    compatible,
    currentRunnable,
    canPublish: Boolean(data && !data.published && compatible && !dirty),
    canStart: currentRunnable && canRun,
    showLaunch: compatible,
  };
}

type ProcessLoadState = 'forbidden' | 'loading' | 'error' | 'empty' | 'ready';
function processLoadState(
  allowed: boolean,
  pending: boolean,
  error: unknown,
  data: Template | undefined,
): ProcessLoadState {
  if (!allowed) return 'forbidden';
  if (pending) return 'loading';
  if (error) return 'error';
  return data ? 'ready' : 'empty';
}

function ProcessLoadStatus({
  state,
  error,
  onRetry,
}: Readonly<{
  state: ProcessLoadState;
  error: unknown;
  onRetry: () => unknown;
}>) {
  const t = useText();
  if (state === 'empty') return null;
  if (state === 'forbidden')
    return (
      <AppShell title={t('processTitle')}>
        <NoPermission permission="templates.publish" />
      </AppShell>
    );
  return (
    <AppShell title={t('processTitle')}>
      <Panel>
        {state === 'loading' ? (
          <SkeletonRows rows={6} />
        ) : (
          <ErrorState error={error} onRetry={onRetry} />
        )}
      </Panel>
    </AppShell>
  );
}

function ProcessGraphContent({
  data,
  compatible,
  workspaceKey,
  violations,
  reportDirty,
  save,
  saving,
}: Readonly<{
  data: Template;
  compatible: boolean;
  workspaceKey: string;
  violations: Violation[];
  reportDirty: (dirty: boolean) => void;
  save: (body: ProcessBody) => void;
  saving: boolean;
}>) {
  const t = useText();
  if (compatible)
    return (
      <ProcessWorkspace
        key={workspaceKey}
        body={data.body}
        parentPublished={data.published}
        newDraft={data.revision === 1 && !data.published}
        executionManifest={data.execution_manifest}
        violations={violations}
        onDirtyChange={reportDirty}
        onSave={save}
        saving={saving}
      />
    );
  return (
    <div className="flex min-w-0 flex-col gap-4 p-4">
      <p className="text-sm text-muted-foreground">{t('processInvalidGraphNotice')}</p>
      <details className="min-w-0">
        <summary className="cursor-pointer text-sm font-medium">
          {t('processHistoryBodyTitle')}
        </summary>
        <pre className="mt-2 max-h-96 overflow-auto whitespace-pre-wrap break-all rounded-md bg-muted p-4 text-xs">
          {JSON.stringify(data.body, null, 2)}
        </pre>
      </details>
    </div>
  );
}

function ProcessPage() {
  const t = useText();
  const { name } = Route.useParams();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [runOpen, setRunOpen] = useState(false);
  const [dirty, setDirty] = useState(false);
  const dirtyRef = useRef(false);
  const [conflict, setConflict] = useState<'revision' | 'publication' | null>(null);
  const [snapshot, setSnapshot] = useState<Template | null>(null);
  const [violations, setViolations] = useState<Violation[]>([]);
  const template = useQuery({
    queryKey: ['templates', name],
    queryFn: () => api.getTemplate(name),
    enabled: can('templates.publish'),
  });
  const data = snapshot?.name === name ? snapshot : template.data;
  const reportDirty = useCallback(
    (next: boolean) => {
      dirtyRef.current = next;
      if (next && data) setSnapshot((previous) => (previous?.name === name ? previous : data));
      setDirty(next);
    },
    [data, name],
  );
  const policy = processWorkspacePolicy(data, dirty, can('runs.start'));
  const save = useMutation({
    mutationFn: (body: ProcessBody) => {
      if (!data) throw new Error(t('processNotLoaded'));
      return api.updateTemplate(name, body, data.revision);
    },
    onSuccess: (saved) => {
      dirtyRef.current = false;
      setDirty(false);
      setConflict(null);
      setSnapshot(null);
      setViolations([]);
      queryClient.setQueryData(['templates', name], saved);
      void queryClient.invalidateQueries({ queryKey: ['templates'] });
      toast.success(t('processSaved'));
    },
    onError: (error: Error) => {
      if (error instanceof ApiError && error.status === 409) setConflict('revision');
      showProcessError(error, t('processGraphInvalid'), setViolations, t('processConflict'));
    },
  });
  const publish = useMutation({
    mutationFn: (candidate?: { revision: number; candidate_fingerprint: string }) => {
      if (
        !data ||
        conflict ||
        dirtyRef.current ||
        (candidate ? !data.published || candidate.revision !== data.revision : !policy.canPublish)
      )
        throw new Error(t('processConflict'));
      return candidate
        ? api.publishTemplate(name, candidate.revision, {
            refresh_pins: true,
            expected_manifest_fingerprint: candidate.candidate_fingerprint,
          })
        : api.publishTemplate(name, data.revision);
    },
    onSuccess: (saved) => {
      if (dirtyRef.current) setConflict('revision');
      queryClient.setQueryData(['templates', name], saved);
      void queryClient.invalidateQueries({ queryKey: ['templates'] });
      toast.success(t('processPublishedToast'));
    },
    onError: (error: Error) => {
      // Publication's 409 also includes rejected frozen dependencies, not only revisions.
      if (
        error instanceof ApiError &&
        !(error instanceof ApiValidationError) &&
        error.status === 409
      )
        setConflict('publication');
      showProcessError(
        error,
        t('processPublishRejected'),
        setViolations,
        t('processPublicationConflict'),
      );
    },
  });
  const loadState = processLoadState(
    can('templates.publish'),
    template.isPending,
    template.error,
    data,
  );
  if (loadState !== 'ready' || !data)
    return (
      <ProcessLoadStatus state={loadState} error={template.error} onRetry={template.refetch} />
    );
  return (
    <AppShell
      backTo="/processes"
      title={data.name}
      wide
      subtitle={data.published ? t('processPublishedF') : t('processDraft')}
      actions={
        <ProcessActions
          published={data.published}
          canPublish={policy.canPublish && !conflict}
          publishHint={dirty ? t('workspaceUnsaved') : undefined}
          pending={save.isPending || publish.isPending}
          canStart={policy.canStart && !conflict}
          onPublish={() => {
            publish.mutate();
          }}
          onRun={() => {
            setRunOpen(true);
          }}
        />
      }
    >
      {conflict ? (
        <div
          role="alert"
          className="flex flex-col gap-2 rounded-md border border-border p-4 text-sm"
        >
          <p>{t(conflict === 'publication' ? 'processPublicationConflict' : 'processConflict')}</p>
          <p>{t('formStaleReloadHint')}</p>
          <Button
            variant="outline"
            className="self-start"
            onClick={() => {
              void template.refetch().then((result) => {
                if (result.isSuccess) {
                  setSnapshot(null);
                  setDirty(false);
                  dirtyRef.current = false;
                  setConflict(null);
                  setViolations([]);
                }
              });
            }}
          >
            {t('formStaleReload')}
          </Button>
        </div>
      ) : null}
      <Panel className="max-sm:border-0 max-sm:p-0">
        <ProcessGraphContent
          data={data}
          compatible={policy.compatible}
          workspaceKey={name + ':' + String(data.revision)}
          violations={violations}
          reportDirty={reportDirty}
          save={save.mutate}
          saving={save.isPending}
        />
      </Panel>
      <section className="grid items-start gap-2 lg:grid-cols-2">
        {data.published ? (
          <ProcessDisclosure title={t('pinsTitle')}>
            <ProcessPins
              key={`${name}:${String(dirty)}`}
              name={name}
              revision={data.revision}
              blocked={dirty || conflict !== null}
              pending={save.isPending || publish.isPending}
              onRefresh={(candidate) => publish.mutateAsync(candidate)}
              onViolations={setViolations}
              onReload={() => {
                void template.refetch();
              }}
            />
          </ProcessDisclosure>
        ) : null}
        <ProcessDisclosure title={t('processSchedulesTitle')}>
          <SchedulesPanel name={name} canCreate={policy.currentRunnable && can('runs.start')} />
        </ProcessDisclosure>
        <ProcessDisclosure title={t('processRunsTitle')}>
          <ProcessRunsPanel name={name} canRead={can('runs.read')} />
        </ProcessDisclosure>
      </section>
      {policy.showLaunch ? (
        <ProcessLaunchDialog
          name={name}
          intent={{ kind: 'run' }}
          open={runOpen}
          onOpenChange={setRunOpen}
        />
      ) : null}
    </AppShell>
  );
}

import { createFileRoute, Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { api, type RunStatus, type RunSummary } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { FilterSelect, ListTabs } from '@/components/urm/list-controls';
import { Mono, Panel, Pill, type Tone } from '@/components/urm/primitives';
import { EmptyState, NoPermission, QueryBoundary } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { useSectionTitle } from '@/navigation';
import { formatDateTime, formatDuration } from '@/lib/format';
import { DEFAULT_PAGE_SIZE } from '@/lib/pagination';
import { canonicalTableSearch, serverTableState } from '@/lib/table-filters';
import { runStatusLabel, workflowTypeLabel, workflowTypeOptions } from '@/lib/vocabulary';
import { useLanguage, type Language } from '@/i18n/context';
import { translate, documentLanguage, useText } from '@/i18n/messages';

const STATUS_TONE: Record<RunStatus, Tone> = {
  running: 'brand',
  succeeded: 'ok',
  failed: 'danger',
  canceled: 'unknown',
};

export const Route = createFileRoute('/runs')({
  validateSearch: (
    search: Record<string, unknown>,
  ): {
    status?: string | undefined;
    type?: string | undefined;
    page?: number | undefined;
    pageSize?: number | undefined;
    filters?: string | undefined;
  } => ({
    status: typeof search.status === 'string' && search.status ? search.status : undefined,
    type: typeof search.type === 'string' && search.type ? search.type : undefined,
    ...canonicalTableSearch(search),
  }),
  head: () => ({
    meta: [
      { title: translate('metaRunsTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaRunsDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaRunsTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaRunsOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: RunsRoute,
});

function RunsRoute() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  return pathname === '/runs' || pathname === '/runs/' ? <RunsPage /> : <Outlet />;
}

const RUN_COLUMN_STATUSES: (RunStatus | '')[] = ['', 'running', 'failed', 'succeeded', 'canceled'];

function runLabel(run: RunSummary, language: Language): string {
  return run.template_name ?? workflowTypeLabel(run.workflow_type, language);
}

function buildRunColumns({
  t,
  language,
}: Readonly<{ t: ReturnType<typeof useText>; language: Language }>): DataColumn<RunSummary>[] {
  return [
    {
      id: 'process',
      header: t('processTitle'),
      required: true,
      filter: { kind: 'text', hint: t('tableFilterProcessHint') },
      cell: (run) => (
        <Link to="/runs/$id" params={{ id: run.id }} className="flex min-w-0 flex-col gap-1">
          <span className="text-sm font-medium text-foreground [overflow-wrap:anywhere]">
            {runLabel(run, language)}
          </span>
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground [overflow-wrap:anywhere]">
            {run.source_name}
            {run.is_dry_run ? <Pill tone="neutral">{t('dryRunPill')}</Pill> : null}
            {run.schedule_id ? <Pill tone="neutral">{t('scheduledPill')}</Pill> : null}
          </span>
        </Link>
      ),
    },
    {
      id: 'status',
      header: t('columnStatus'),
      required: true,
      filter: {
        kind: 'select',
        options: RUN_COLUMN_STATUSES.filter((status): status is RunStatus => Boolean(status)).map(
          (status) => ({
            value: status,
            label: runStatusLabel(status, language),
          }),
        ),
      },
      className: 'whitespace-nowrap',
      cell: (run) => (
        <Pill tone={STATUS_TONE[run.status]} pulse={run.status === 'running'}>
          {runStatusLabel(run.status, language)}
        </Pill>
      ),
    },
    {
      id: 'started',
      header: t('columnTime'),
      filter: { kind: 'date' },
      className: 'whitespace-nowrap tabular-nums',
      cell: (run) => <Mono>{formatDateTime(run.started_at)}</Mono>,
    },
    {
      id: 'duration',
      header: t('columnDuration'),
      filter: { kind: 'number', hint: t('tableFilterSecondsHint') },
      className: 'whitespace-nowrap tabular-nums',
      cell: (run) => <Mono>{formatDuration(run.started_at, run.finished_at)}</Mono>,
    },
  ];
}

function RunsPage() {
  const title = useSectionTitle('/runs');
  const { language } = useLanguage();
  const t = useText();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const { can } = useSession();
  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const filters = search.filters;

  const runs = useQuery({
    queryKey: ['runs', { status: search.status, type: search.type, page, pageSize, filters }],
    queryFn: () =>
      api.listRuns({
        status: search.status,
        workflow_type: search.type,
        filters,
        limit: pageSize,
        offset: (page - 1) * pageSize,
      }),
    enabled: can('runs.read'),
    placeholderData: keepPreviousData,
    refetchInterval: 10_000,
  });

  if (!can('runs.read')) {
    return (
      <AppShell title={title}>
        <NoPermission permission="runs.read" />
      </AppShell>
    );
  }

  const columns = buildRunColumns({ t, language });

  return (
    <AppShell title={title}>
      <Panel>
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <ListTabs
            value={search.status ?? ''}
            className="mb-0 pb-0"
            items={RUN_COLUMN_STATUSES.map((status) => ({
              value: status,
              label: status ? runStatusLabel(status, language) : t('runsAll'),
            }))}
            onChange={(status) =>
              navigate({ search: { ...search, status: status || undefined, page: undefined } })
            }
          />
          <FilterSelect
            label={t('runsAllTypes')}
            value={search.type ?? 'all'}
            onChange={(value) =>
              navigate({
                search: { ...search, type: value === 'all' ? undefined : value, page: undefined },
              })
            }
            options={[{ value: 'all', label: t('runsAllTypes') }, ...workflowTypeOptions(language)]}
          />
        </div>

        <QueryBoundary query={runs} rows={8}>
          {(collection) => {
            const tableState = serverTableState(search, navigate, {
              page,
              pageSize,
              total: collection.total,
            });
            return (
              <DataTable
                id="runs"
                label={title}
                columns={columns}
                data={collection.items}
                rowKey={(run) => run.id}
                rowLabel={(run) => runLabel(run, language)}
                emptyState={<EmptyState title={t('runsEmptyTitle')} hint={t('runsEmptyHint')} />}
                {...tableState}
              />
            );
          }}
        </QueryBoundary>
      </Panel>
    </AppShell>
  );
}

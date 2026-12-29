import { createFileRoute, Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useRef, useState } from 'react';
import { ArrowUpRight } from 'lucide-react';
import { toast } from 'sonner';
import { api, type RunStatus, type RunSummary } from '@/api';
import { Button } from '@/components/ui/button';
import { AppShell } from '@/components/urm/app-shell';
import { ConfirmDangerous } from '@/components/urm/confirm-dangerous';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { FilterSelect, ListTabs } from '@/components/urm/list-controls';
import { Mono, Panel, Pill, type Tone } from '@/components/urm/primitives';
import { EmptyState, NoPermission, QueryBoundary } from '@/components/urm/states';
import { RowActionBar } from '@/components/urm/row-actions';
import { useRunFeed } from '@/hooks/use-run-feed';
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
    window?: 'overview' | undefined;
    status?: string | undefined;
    type?: string | undefined;
    page?: number | undefined;
    pageSize?: number | undefined;
    filters?: string | undefined;
  } => ({
    window: search.window === 'overview' && search.status === 'failed' ? 'overview' : undefined,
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

function cancellationTarget(run: RunSummary, language: Language): string {
  return `${runLabel(run, language)} · ${formatDateTime(run.started_at)} · ${run.id}`;
}

function buildRunColumns({
  t,
  language,
}: Readonly<{ t: ReturnType<typeof useText>; language: Language }>): DataColumn<RunSummary>[] {
  return [
    {
      id: 'process',
      getFilterValue: (run) => [run.template_name ?? '', run.source_name ?? ''],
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
      getFilterValue: (run) => run.status,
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
      getFilterValue: (run) => run.started_at,
      header: t('columnTime'),
      filter: { kind: 'date' },
      className: 'whitespace-nowrap tabular-nums',
      cell: (run) => <Mono>{formatDateTime(run.started_at)}</Mono>,
    },
    {
      id: 'duration',
      getFilterValue: (run) =>
        run.finished_at
          ? Math.max(
              0,
              Math.round((Date.parse(run.finished_at) - Date.parse(run.started_at)) / 1000),
            )
          : null,
      header: t('columnDuration'),
      filter: { kind: 'number', hint: t('tableFilterSecondsHint') },
      className: 'whitespace-nowrap tabular-nums',
      cell: (run) => <Mono>{formatDuration(run.started_at, run.finished_at)}</Mono>,
    },
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px text-right',
      cell: (run) => (
        <RowActionBar
          menuLabel={t('entityActions', { name: runLabel(run, language) })}
          inline={[
            {
              id: 'open',
              label: t('openRun'),
              ariaLabel: `${t('openRun')}: ${runLabel(run, language)}`,
              icon: <ArrowUpRight className="size-4" aria-hidden="true" />,
              link: <Link to="/runs/$id" params={{ id: run.id }} />,
            },
          ]}
        />
      ),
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
  const [target, setTarget] = useState<RunSummary[]>([]);
  const [pending, setPending] = useState(false);
  const [outcomes, setOutcomes] = useState<{ id: string; label: string; ok: boolean }[]>([]);
  const inFlight = useRef(false);
  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const filters = search.filters;

  const scoped = search.window === 'overview';
  const feed = useRunFeed(scoped && can('runs.read'));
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
    enabled: !scoped && can('runs.read'),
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
        {outcomes.length > 0 ? (
          <div role="status" className="mb-3 space-y-1 text-sm">
            {outcomes.map((outcome) => (
              <div key={outcome.id}>
                <Mono>{outcome.label}</Mono>:{' '}
                {outcome.ok
                  ? t('runCancelRequestedToast')
                  : language === 'ru'
                    ? 'Не удалось запросить отмену'
                    : 'Cancellation request failed'}
              </div>
            ))}
          </div>
        ) : null}
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <ListTabs
            value={search.status ?? ''}
            className="mb-0 pb-0"
            items={RUN_COLUMN_STATUSES.map((status) => ({
              value: status,
              label: status ? runStatusLabel(status, language) : t('runsAll'),
            }))}
            onChange={(status) =>
              navigate({
                search: {
                  ...search,
                  window: undefined,
                  status: status || undefined,
                  page: undefined,
                },
              })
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

        <QueryBoundary query={scoped ? feed : runs} rows={8}>
          {(collection) => {
            const failures = scoped ? feed.data?.failures : undefined;
            const items = failures
              ? failures.runs.filter((run) => !search.type || run.workflow_type === search.type)
              : collection.items;
            const tableState = scoped
              ? {}
              : serverTableState(search, navigate, { page, pageSize, total: collection.total });
            return (
              <DataTable
                key={scoped ? 'overview' : 'all'}
                id="runs"
                label={title}
                columns={columns}
                data={items}
                rowKey={(run) => run.id}
                rowLabel={(run) => runLabel(run, language)}
                toolbar={
                  failures && (
                    <>
                      <span className="text-sm text-muted-foreground">
                        {failures.scope === 'page'
                          ? t('failuresWindowPage', { count: failures.sampleSize })
                          : t('failuresWindowDay')}
                      </span>
                      <Link
                        className="text-sm text-primary hover:underline"
                        to="/runs"
                        search={{ status: 'failed' }}
                      >
                        {t('allFailures')}
                      </Link>
                    </>
                  )
                }
                selection={{
                  scope: JSON.stringify([
                    scoped,
                    search.status,
                    search.type,
                    page,
                    pageSize,
                    filters,
                  ]),
                  eligible: () => true,
                  label: (run) =>
                    `${language === 'ru' ? 'Выбрать' : 'Select'} ${runLabel(run, language)} (${run.id})`,
                  actions: (selected, clear) => (
                    <>
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          const links = selected
                            .map(
                              (run) =>
                                new URL(
                                  `/runs/${encodeURIComponent(run.id)}`,
                                  window.location.origin,
                                ).href,
                            )
                            .join('\n');
                          void Promise.resolve()
                            .then(() => navigator.clipboard.writeText(links))
                            .then(
                              () =>
                                toast.success(
                                  language === 'ru' ? 'Ссылки скопированы' : 'Links copied',
                                ),
                              () =>
                                toast.error(
                                  language === 'ru'
                                    ? 'Не удалось скопировать ссылки'
                                    : 'Could not copy links',
                                ),
                            );
                        }}
                      >
                        {language === 'ru' ? 'Копировать ссылки' : 'Copy links'}
                      </Button>
                      {can('runs.cancel') && selected.some((run) => run.status === 'running') ? (
                        <Button
                          size="sm"
                          variant="destructive"
                          disabled={pending}
                          onClick={() => {
                            setTarget(selected.filter((run) => run.status === 'running'));
                            clear();
                          }}
                        >
                          {t('runCancelConfirmLabel')}
                        </Button>
                      ) : null}
                    </>
                  ),
                }}
                emptyState={
                  scoped ? (
                    <EmptyState title={t('noWindowFailures')} />
                  ) : (
                    <EmptyState title={t('runsEmptyTitle')} hint={t('runsEmptyHint')} />
                  )
                }
                {...tableState}
              />
            );
          }}
        </QueryBoundary>
      </Panel>
      <ConfirmDangerous
        open={target.length > 0}
        onOpenChange={(open) => {
          if (!open && !inFlight.current) setTarget([]);
        }}
        title={t('runCancelConfirmTitle')}
        description={t('runCancelConfirmDescription')}
        confirmWord={t('runCancelConfirmWord')}
        confirmLabel={t('runCancelConfirmLabel')}
        consequences={target.map((run) => cancellationTarget(run, language))}
        pending={pending}
        onConfirm={() => {
          if (inFlight.current || !can('runs.cancel')) return;
          inFlight.current = true;
          setPending(true);
          setOutcomes([]);
          void Promise.all(
            target.map(async (run) => {
              try {
                await api.cancelRun(run.id);
                return {
                  id: run.id,
                  label: cancellationTarget(run, language),
                  ok: true,
                };
              } catch {
                return {
                  id: run.id,
                  label: cancellationTarget(run, language),
                  ok: false,
                };
              }
            }),
          )
            .then((results) => {
              setOutcomes(results);
              setTarget([]);
              void runs.refetch();
            })
            .finally(() => {
              inFlight.current = false;
              setPending(false);
            });
        }}
      />
    </AppShell>
  );
}

import { ArrowUpRight } from 'lucide-react';
import { Checkbox } from '@/components/ui/checkbox';
import { Button } from '@/components/ui/button';
import { createFileRoute, Link, useNavigate } from '@tanstack/react-router';
import { useQuery, type UseQueryResult } from '@tanstack/react-query';
import { api, type Collection, type DeadAccount } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { RowActionBar } from '@/components/urm/row-actions';
import { AuditTable } from '@/components/urm/audit-table';
import { ReportPeriod } from '@/components/urm/report-period';
import { FilterSelect } from '@/components/urm/list-controls';
import { DnValue, Mono, Pill } from '@/components/urm/primitives';
import { EmptyState, ErrorState, QueryBoundary, SkeletonRows } from '@/components/urm/states';
import { PermissionPage } from '@/components/urm/permission-page';
import { AccessInventory } from '@/components/urm/access-inventory';
import { accessSearch, type AccessSearch } from '@/lib/access-inventory';
import { INACTIVITY_DAYS, useInactiveAccounts } from '@/hooks/use-inactive-accounts';
import { useSession } from '@/hooks/use-session';
import { useSectionTitle } from '@/navigation';
import { translate, documentLanguage, useText } from '@/i18n/messages';
import { formatDate, formatDays, formatNumber } from '@/lib/format';
import { DEFAULT_PAGE_SIZE, pageFromSearch, pageSizeFromSearch } from '@/lib/pagination';
import {
  encodeTableFilters,
  parseTableFilters,
  serverTableState,
  type TableFilters,
} from '@/lib/table-filters';

export interface ReportsSearch extends AccessSearch {
  report?: 'access' | 'inactive' | 'events' | undefined;
  days?: number | undefined;
  never?: boolean | undefined;
  pageSize?: number | undefined;
  filters?: string | undefined;
}

export const Route = createFileRoute('/reports')({
  validateSearch: (search: Record<string, unknown>): ReportsSearch => ({
    ...accessSearch(search),
    report:
      search.report === 'access' || search.report === 'inactive' || search.report === 'events'
        ? search.report
        : undefined,
    days: Number(search.days) > 0 ? Number(search.days) : undefined,
    never: search.never === true || search.never === 'true' ? true : undefined,
    page: pageFromSearch(search.page),
    pageSize: pageSizeFromSearch(search.pageSize),
    filters: encodeTableFilters(parseTableFilters(search.filters)),
  }),
  head: () => ({
    meta: [
      { title: translate('metaReportsTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaReportsDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaReportsTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaReportsOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: ReportsPage,
});

function DeadAccountMetrics({ account }: Readonly<{ account: DeadAccount }>) {
  const t = useText();
  const metrics: string[] = [];
  if (account.password_changed_at) {
    metrics.push(t('reportsPasswordChanged', { date: formatDate(account.password_changed_at) }));
  }
  if (account.account_expires_at) {
    metrics.push(t('reportsAccountExpires', { date: formatDate(account.account_expires_at) }));
  }
  if (account.bad_password_count) {
    metrics.push(t('reportsBadPasswordCount', { count: formatNumber(account.bad_password_count) }));
  }
  if (!metrics.length) return null;
  return (
    <ul className="flex flex-col gap-2 text-sm text-muted-foreground [overflow-wrap:anywhere]">
      {metrics.map((metric) => (
        <li key={metric}>{metric}</li>
      ))}
    </ul>
  );
}

function DeadAccountLastLogin({ account }: Readonly<{ account: DeadAccount }>) {
  const t = useText();
  if (account.last_login_at) {
    return (
      <span className="text-sm text-foreground">
        {t('reportsLastLogin', { date: formatDate(account.last_login_at) })} ·{' '}
        {formatDays(account.days_inactive)}
      </span>
    );
  }
  return <Pill tone="unknown">{t('reportsLoginUnknown')}</Pill>;
}

function buildDeadAccountColumns({
  t,
  canReadPerson,
}: Readonly<{ t: ReturnType<typeof useText>; canReadPerson: boolean }>): DataColumn<DeadAccount>[] {
  return [
    {
      id: 'account',
      header: t('accountLabel'),
      required: true,
      filter: { kind: 'text' },
      cell: (account) => (
        <div className="flex min-w-0 flex-col gap-1">
          <span className="text-sm font-medium text-foreground [overflow-wrap:anywhere]">
            {account.display_name ?? account.login}
          </span>
          <div className="flex flex-wrap items-start gap-x-2 gap-y-1">
            <Mono>{account.login}</Mono>
            <span className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
              {account.source_name}
            </span>
          </div>
        </div>
      ),
    },
    {
      id: 'lastLogin',
      header: t('attrLastLogin'),
      required: true,
      filter: { kind: 'date' },
      cell: (account) => <DeadAccountLastLogin account={account} />,
    },
    {
      id: 'state',
      header: t('reportsState'),
      required: true,
      filter: {
        kind: 'select',
        options: [
          { value: 'password_must_change', label: t('reportsPasswordMustChange') },
          { value: 'unlinked', label: t('personUnlinked') },
        ],
      },
      cell: (account) => (
        <div className="flex flex-wrap items-center gap-2">
          {account.locked_at ? (
            <Pill tone="danger">
              {t('reportsAccountLocked', { date: formatDate(account.locked_at) })}
            </Pill>
          ) : null}
          {account.password_must_change ? (
            <Pill tone="warn">{t('reportsPasswordMustChange')}</Pill>
          ) : null}
          {!account.person_id ? <Pill tone="unknown">{t('personUnlinked')}</Pill> : null}
        </div>
      ),
    },
    {
      id: 'card',
      header: t('card'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (account) => {
        const label = account.person_name ?? account.display_name ?? account.login;
        return account.person_id && canReadPerson ? (
          <RowActionBar
            menuLabel={t('entityActions', { name: label })}
            inline={[
              {
                id: 'card',
                label: t('card'),
                ariaLabel: `${t('card')}: ${label}`,
                icon: <ArrowUpRight className="size-4" aria-hidden="true" />,
                link: <Link to="/people/$id" params={{ id: account.person_id }} />,
              },
            ]}
          />
        ) : null;
      },
    },
  ];
}

function DeadAccountResults({
  query,
  page,
  pageSize,
  onPageChange,
  onPageSizeChange,
  filters,
  onFiltersChange,
}: Readonly<{
  query: UseQueryResult<Collection<DeadAccount>>;
  page: number;
  pageSize: number;
  onPageChange: (page: number) => void;
  onPageSizeChange: (size: number) => void;
  filters: TableFilters;
  onFiltersChange: (filters: TableFilters) => void;
}>) {
  const t = useText();
  const { can } = useSession();
  if (query.isPending) return <SkeletonRows rows={8} />;
  if (query.error) return <ErrorState error={query.error} onRetry={query.refetch} />;
  const columns = buildDeadAccountColumns({ t, canReadPerson: can('people.read') });
  return (
    <DataTable
      id="reports-dead-accounts"
      label={t('reportsDeadTitle')}
      columns={columns}
      data={query.data.items}
      rowKey={(account) => account.account_id}
      rowLabel={(account) => account.display_name ?? account.login}
      emptyState={
        <EmptyState title={t('reportsDeadEmptyTitle')} hint={t('reportsDeadEmptyHint')} />
      }
      columnFilters={filters}
      onColumnFiltersChange={onFiltersChange}
      renderDetails={(account) => (
        <div className="flex min-w-0 flex-col gap-4">
          <DeadAccountMetrics account={account} />
          <DnValue value={account.external_id} />
        </div>
      )}
      toolbar={
        <p className="text-sm text-muted-foreground">
          {t('reportsFound', { count: formatNumber(query.data.total) })}
        </p>
      }
      pagination={{
        page,
        pageSize,
        total: query.data.total,
        onPageChange,
        onPageSizeChange,
      }}
    />
  );
}

function ReportsPage() {
  const title = useSectionTitle('/reports');
  const t = useText();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const { can } = useSession();
  const report = search.report ?? (can('access.read') ? 'access' : 'inactive');
  const permission = report === 'access' ? 'access.read' : 'audit.read';
  const days = search.days ?? INACTIVITY_DAYS;
  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const filters = search.filters;
  const dead = useInactiveAccounts(report === 'inactive' && can('audit.read'), search);
  const events = useQuery({
    queryKey: ['audit', { page, pageSize, filters }],
    queryFn: () => api.listAuditEvents({ limit: pageSize, offset: (page - 1) * pageSize, filters }),
    enabled: report === 'events' && can('audit.read'),
  });
  if (!can(permission)) return <PermissionPage title={title} permission={permission} />;
  return (
    <AppShell title={title}>
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-3 border-b pb-3">
        {can('audit.read') ? (
          <fieldset className="flex min-w-0 flex-wrap gap-1">
            <legend className="sr-only">{t('reportsChooseTask')}</legend>
            {(['access', 'events', 'inactive'] as const)
              .filter((value) => value !== 'access' || can('access.read'))
              .map((value) => (
                <Button
                  key={value}
                  size="sm"
                  variant={report === value ? 'secondary' : 'ghost'}
                  aria-pressed={report === value}
                  onClick={() => {
                    void navigate({ search: { report: value } });
                  }}
                >
                  {t(
                    value === 'access'
                      ? 'reportsAccessTitle'
                      : value === 'events'
                        ? 'reportsEvents'
                        : 'reportsDeadTitle',
                  )}
                </Button>
              ))}
          </fieldset>
        ) : (
          <h2 className="text-sm font-medium">{t('reportsAccessTitle')}</h2>
        )}
        <ReportPeriod
          key={report}
          fields={
            report === 'events'
              ? ['time']
              : report === 'inactive'
                ? ['lastLogin']
                : ['observed', 'granted', 'term', 'revoked']
          }
          filters={filters}
          onApply={(next, field) => {
            const history = field === 'revoked' && parseTableFilters(next).revoked;
            void navigate({
              search: {
                ...search,
                report,
                filters: next,
                page: undefined,
                ...(history ? { view: 'history' as const } : {}),
              },
            });
          }}
        />
      </div>
      {report === 'events' ? (
        <QueryBoundary query={events} rows={8}>
          {(collection) => (
            <AuditTable
              report
              collection={collection}
              tableState={serverTableState(search, navigate, {
                page,
                pageSize,
                total: collection.total,
              })}
            />
          )}
        </QueryBoundary>
      ) : report === 'access' ? (
        <AccessInventory
          embedded={true}
          heading={t('reportsAccessTitle')}
          search={{
            view: search.view ?? 'all',
            q: search.q,
            source: search.source,
            page: search.page,
            pageSize: search.pageSize,
            filters: accessSearch({ filters: search.filters }).filters,
          }}
          onSearchChange={(next) => {
            void navigate({ search: { ...next, report: 'access' } });
          }}
        />
      ) : (
        <section aria-label={t('reportsDeadTitle')} className="min-w-0">
          <h2 className="sr-only">{t('reportsDeadTitle')}</h2>
          <div className="flex flex-wrap items-center gap-2 pb-4">
            <FilterSelect
              label={t('reportsPeriod')}
              value={String(days)}
              onChange={(value) =>
                navigate({ search: { ...search, days: Number(value), page: undefined } })
              }
              options={[7, 14, 30, 60, 90, 180, 365].map((value) => ({
                value: String(value),
                label: t('reportsNoLogin', { span: formatDays(value) }),
              }))}
            />
            <label className="flex min-h-9 items-center gap-2 text-xs">
              <Checkbox
                checked={Boolean(search.never)}
                onCheckedChange={(checked) => {
                  void navigate({
                    search: { ...search, never: checked === true || undefined, page: undefined },
                  });
                }}
              />
              {t('reportsIncludeUndated')}
            </label>
          </div>
          <DeadAccountResults
            query={dead}
            page={page}
            pageSize={pageSize}
            filters={parseTableFilters(search.filters)}
            onFiltersChange={(next) => {
              void navigate({
                search: { ...search, filters: encodeTableFilters(next), page: undefined },
              });
            }}
            onPageChange={(next) => {
              void navigate({ search: { ...search, page: next } });
            }}
            onPageSizeChange={(size) => {
              void navigate({ search: { ...search, page: undefined, pageSize: size } });
            }}
          />
        </section>
      )}
    </AppShell>
  );
}

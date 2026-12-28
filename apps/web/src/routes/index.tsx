import { createFileRoute, Link } from '@tanstack/react-router';
import { useQuery } from '@tanstack/react-query';
import { useMemo, type ReactNode } from 'react';
import { ArrowRight, ShieldAlert } from 'lucide-react';
import { api, type RunSummary } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { Panel, Pill, type Tone } from '@/components/urm/primitives';
import { GrantNoticeSummary } from '@/components/urm/grant-notice-policy';
import { PersonHistory } from '@/components/urm/person-history';
import { Button } from '@/components/ui/button';
import { INACTIVITY_DAYS, useInactiveAccounts } from '@/hooks/use-inactive-accounts';
import { useSession } from '@/hooks/use-session';
import { formatDateTime, formatNumber, formatRelativeDays } from '@/lib/format';
import { directoryState, runStatusLabel, workflowTypeLabel } from '@/lib/vocabulary';
import { directoryLabel } from '@/lib/directory-label';
import {
  RUN_FEED_LIMIT,
  failuresInWindow,
  groupRunFeed,
  selectPrimaryRisk,
  type FailureWindow,
  type PrimaryRisk,
  type RiskKind,
  type RunFeedGroup,
} from '@/lib/dashboard-metrics';
import { useLanguage, type Language } from '@/i18n/context';
import { translate, documentLanguage, useText } from '@/i18n/messages';

export const Route = createFileRoute('/')({
  head: () => ({
    meta: [
      { title: translate('metaOverviewTitle', documentLanguage()) },
      { name: 'description', content: translate('metaOverviewDescription', documentLanguage()) },
      { property: 'og:title', content: translate('metaOverviewTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaOverviewOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary_large_image' },
    ],
  }),
  component: DashboardPage,
});

const RUN_TONES: Record<RunSummary['status'], Tone> = {
  failed: 'danger',
  succeeded: 'ok',
  running: 'brand',
  canceled: 'unknown',
};

/** The risk owns the status colour; its links only navigate to the relevant work. */
const RISK_CARD: Record<RiskKind, string> = {
  'grant-overdue': 'text-danger',
  'grant-approaching': 'text-warn',
  'dead-accounts': 'text-warn',
  'failed-runs': 'text-danger',
  clear: 'text-muted-foreground',
  unknown: 'text-muted-foreground',
};

function riskHeadline(
  risk: PrimaryRisk,
  personName: string | undefined,
  t: ReturnType<typeof useText>,
): string {
  switch (risk.kind) {
    case 'grant-overdue':
    case 'grant-approaching':
      return (
        personName ??
        (risk.grant
          ? directoryLabel(null, risk.grant.group_locator_dn ?? risk.grant.group_external_id)
          : t('unknown'))
      );
    case 'dead-accounts':
      return t('riskDeadTitle');
    case 'failed-runs':
      return t('riskFailuresTitle');
    case 'clear':
      return t('riskClearTitle');
    case 'unknown':
      return t('riskUnknownTitle');
  }
}

function riskDetail(risk: PrimaryRisk, t: ReturnType<typeof useText>): string {
  const where = risk.grant
    ? `${directoryLabel(null, risk.grant.group_locator_dn ?? risk.grant.group_external_id)} · ${risk.grant.source_name}`
    : '—';
  switch (risk.kind) {
    case 'grant-overdue':
      return [t('riskGrantOverdue'), where].join(' · ');
    case 'grant-approaching':
      return [t('riskGrantApproaching'), where].join(' · ');
    case 'dead-accounts':
      return t('riskDeadDetail', { days: INACTIVITY_DAYS, count: formatNumber(risk.count ?? 0) });
    case 'failed-runs':
      return risk.runs?.scope === 'page'
        ? t('riskFailuresDetailPage', {
            count: formatNumber(risk.count ?? 0),
            sample: formatNumber(risk.runs.sample),
          })
        : t('riskFailuresDetail', { count: formatNumber(risk.count ?? 0) });
    case 'clear':
      return risk.runs?.scope === 'page'
        ? t('riskClearDetailPage', { sample: formatNumber(risk.runs.sample) })
        : t('riskClearDetail');
    case 'unknown':
      return t('riskUnknownDetail');
  }
}

function RunStatus({ run }: Readonly<{ run: RunSummary }>) {
  const { language } = useLanguage();
  return (
    <Pill tone={RUN_TONES[run.status]} pulse={run.status === 'running'}>
      {runStatusLabel(run.status, language)}
    </Pill>
  );
}

function buildActivityColumns({
  t,
  language,
}: Readonly<{ t: ReturnType<typeof useText>; language: Language }>): DataColumn<RunFeedGroup>[] {
  return [
    {
      id: 'time',
      header: t('columnTime'),
      cell: (group) => formatDateTime(group.latest.started_at),
    },
    {
      id: 'event',
      header: t('columnEvent'),
      cell: (group) => (
        <Link
          to="/runs/$id"
          params={{ id: group.latest.id }}
          className="order-1 truncate font-medium text-foreground hover:underline md:order-none"
        >
          {workflowTypeLabel(group.latest.workflow_type, language)}
          {group.count > 1 ? ` ×${formatNumber(group.count)}` : ''}
        </Link>
      ),
    },
    {
      id: 'object',
      header: t('columnObject'),
      cell: (group) => (group.objects.length > 0 ? group.objects.join(', ') : '—'),
    },
    {
      id: 'status',
      header: t('columnStatus'),
      cell: (group) => <RunStatus run={group.latest} />,
    },
  ];
}

function ActivityRows({ groups }: Readonly<{ groups: readonly RunFeedGroup[] }>) {
  const { language } = useLanguage();
  const t = useText();
  return (
    <DataTable
      id="dashboard-activity"
      label={t('columnEvent')}
      data={groups}
      rowKey={(group) => group.latest.id}
      showControls={false}
      columns={buildActivityColumns({ t, language })}
    />
  );
}

function RecentActivity({
  canRead,
  pending,
  failed,
  groups,
}: Readonly<{
  canRead: boolean;
  pending: boolean;
  failed: boolean;
  groups: readonly RunFeedGroup[];
}>) {
  const t = useText();
  if (!canRead) return <p className="px-5 py-8 text-sm text-muted-foreground">{t('runsDenied')}</p>;
  if (pending)
    return (
      <output className="block px-5 py-8 text-sm text-muted-foreground">
        {t('eventsLoading')}
      </output>
    );
  if (failed)
    return (
      <p role="alert" className="px-5 py-8 text-sm text-muted-foreground">
        {t('eventsUnavailable')}
      </p>
    );
  if (groups.length === 0)
    return <p className="px-5 py-8 text-sm text-muted-foreground">{t('eventsEmpty')}</p>;
  return <ActivityRows groups={groups} />;
}

const RISK_ACTION_CLASS = 'h-auto min-h-9 max-w-full whitespace-normal text-center';

function RiskAction({ risk }: Readonly<{ risk: PrimaryRisk }>) {
  const t = useText();
  const { can } = useSession();
  if (risk.grant && can('people.read') && can('access.read'))
    return (
      <Button className={RISK_ACTION_CLASS} asChild>
        <Link to="/people/$id" params={{ id: risk.grant.person_id }}>
          {t('riskOpenPersonAccess')} <ArrowRight aria-hidden="true" />
        </Link>
      </Button>
    );
  if (risk.kind === 'dead-accounts')
    return (
      <Button variant="outline" className={RISK_ACTION_CLASS} asChild>
        <Link to="/reports" search={{ report: 'inactive' }}>
          {t('riskOpenAccountReport')} <ArrowRight aria-hidden="true" />
        </Link>
      </Button>
    );
  if (risk.kind === 'failed-runs')
    return (
      <Button variant="outline" className={RISK_ACTION_CLASS} asChild>
        <Link to="/runs" search={{ status: 'failed' }}>
          {t('riskOpenFailedRuns')} <ArrowRight aria-hidden="true" />
        </Link>
      </Button>
    );
  return null;
}

function RiskGrantFields({ risk }: Readonly<{ risk: PrimaryRisk }>) {
  const t = useText();
  const { language } = useLanguage();
  const grant = risk.grant;
  if (!grant || (risk.kind !== 'grant-overdue' && risk.kind !== 'grant-approaching'))
    return <span />;
  let notice: ReactNode = null;
  if (!grant.notice_policy) {
    notice = <p className="text-sm text-muted-foreground">{t('grantNoticePolicyMissing')}</p>;
  } else if (grant.notice_policy.stages.length > 0) {
    notice = (
      <div className="min-w-0">
        <span className="block text-xs font-medium text-muted-foreground">
          {t('accessNoticeTitle')}
        </span>
        <span className="mt-1 block text-sm text-muted-foreground">
          <GrantNoticeSummary policy={grant.notice_policy} showUnconfigured={false} />
        </span>
      </div>
    );
  }
  return (
    <div className="flex min-w-0 flex-wrap gap-x-8 gap-y-3">
      <div>
        <span className="block text-xs font-medium text-muted-foreground">
          {risk.kind === 'grant-overdue' ? t('expired') : t('expires')}
        </span>
        <span className="mt-1 block font-mono text-xl text-foreground">
          {grant.expires_at ? formatRelativeDays(grant.expires_at) : t('grantIndefinite')}
        </span>
      </div>
      <div>
        <span className="block text-xs font-medium text-muted-foreground">
          {t('directoryState')}
        </span>
        <span className="mt-1 block text-sm font-medium text-muted-foreground">
          {directoryState(grant, language).label}
        </span>
      </div>
      {notice}
    </div>
  );
}

function RiskCard({
  risk,
  personName,
}: Readonly<{ risk: PrimaryRisk; personName?: string | undefined }>) {
  const t = useText();
  return (
    <div className="min-w-0 rounded-lg border border-border bg-card p-4 lg:col-span-8">
      <span className={`text-xs font-medium ${RISK_CARD[risk.kind]}`}>{t('topRisk')}</span>
      <div className="mt-2 max-w-xl">
        <h2 className="text-lg font-semibold leading-tight text-foreground [overflow-wrap:anywhere]">
          {riskHeadline(risk, personName, t)}
        </h2>
        <p className="mt-2 text-sm text-muted-foreground [overflow-wrap:anywhere]">
          {riskDetail(risk, t)}
        </p>
      </div>
      <div className="mt-4 flex flex-wrap items-end justify-between gap-4">
        <RiskGrantFields risk={risk} />
        <RiskAction risk={risk} />
      </div>
    </div>
  );
}

function MetricTile({
  label,
  value,
  children,
}: Readonly<{ label: string; value: string; children: (body: ReactNode) => ReactNode }>) {
  return children(
    <>
      <span className="text-xs font-medium text-muted-foreground">{label}</span>
      <div className="mt-2 text-2xl font-semibold tabular-nums text-foreground">{value}</div>
    </>,
  );
}

const TILE_CLASS =
  'min-w-0 rounded-lg border border-border bg-card p-4 transition-colors hover:bg-accent/50';

function runCoverageOf(window: FailureWindow) {
  return window.scope === 'unknown' ? null : { scope: window.scope, sample: window.sampleSize };
}

function DashboardPage() {
  const t = useText();
  const { me, can, query: meQuery } = useSession();
  const canReadAudit = can('audit.read');
  const canReadAccess = can('access.read');
  const canReadRuns = can('runs.read');
  const canReadPeople = can('people.read');

  const deadAccounts = useInactiveAccounts(canReadAudit);
  const approaching = useQuery({
    queryKey: ['reports', 'access-grants', 'approaching'],
    queryFn: () => api.reportAccessGrants({ state: 'approaching' }),
    enabled: canReadAudit,
  });
  const overdue = useQuery({
    queryKey: ['reports', 'access-grants', 'overdue'],
    queryFn: () => api.reportAccessGrants({ state: 'overdue' }),
    enabled: canReadAudit,
  });
  const runs = useQuery({
    queryKey: ['runs', { limit: RUN_FEED_LIMIT }],
    queryFn: async () => ({
      ...(await api.listRuns({ limit: RUN_FEED_LIMIT })),
      observedAt: Date.now(),
    }),
    enabled: canReadRuns,
    refetchInterval: 8000,
  });
  const failureWindow = useMemo(
    () => failuresInWindow(runs.data?.items ?? [], runs.data?.observedAt ?? 0, RUN_FEED_LIMIT),
    [runs.data],
  );
  const risk = useMemo(
    () =>
      selectPrimaryRisk({
        accessReadable: canReadAudit,
        accessPending: approaching.isPending || overdue.isPending,
        accessFailed: Boolean(approaching.error ?? overdue.error),
        overdueGrants: overdue.data?.items ?? [],
        approachingGrants: approaching.data?.items ?? [],
        runsReadable: canReadRuns && runs.isSuccess,
        runFailures: failureWindow.scope === 'unknown' ? [] : failureWindow.runs,
        runCoverage: runCoverageOf(failureWindow),
        deadAccounts: canReadAudit && deadAccounts.isSuccess ? deadAccounts.data.total : null,
      }),
    [
      canReadAudit,
      canReadRuns,
      approaching.isPending,
      approaching.error,
      approaching.data,
      overdue.isPending,
      overdue.error,
      overdue.data,
      runs.isSuccess,
      failureWindow,
      deadAccounts.isSuccess,
      deadAccounts.data,
    ],
  );
  const riskGrant = risk.grant;
  const spotlightPerson = useQuery({
    queryKey: ['people', riskGrant?.person_id],
    queryFn: () =>
      riskGrant ? api.getPerson(riskGrant.person_id) : Promise.reject(new Error('no risk')),
    enabled: Boolean(riskGrant?.person_id) && canReadPeople,
  });

  if (meQuery.isPending)
    return (
      <div className="flex min-h-screen items-center justify-center bg-background text-sm text-muted-foreground">
        {t('loading')}
      </div>
    );

  if (me?.permissions.length === 0) {
    return (
      <AppShell title={t('accessDenied')}>
        <Panel className="p-8 text-center">
          <ShieldAlert className="mx-auto size-6 text-danger" />
          <h2 className="mt-4 text-lg font-semibold">{t('roleUnassigned')}</h2>
          <p className="mt-2 text-sm text-muted-foreground">{t('contactAdmin')}</p>
        </Panel>
      </AppShell>
    );
  }

  const feedGroups = groupRunFeed(runs.data?.items ?? []).slice(0, 5);
  const deadValue =
    canReadAudit && deadAccounts.isSuccess ? formatNumber(deadAccounts.data.total) : t('unknown');
  const failuresKnown = canReadRuns && runs.isSuccess && failureWindow.scope !== 'unknown';
  const failuresLabel =
    failureWindow.scope === 'page'
      ? t('failuresWindowPage', { count: failureWindow.sampleSize })
      : t('failuresWindowDay');
  return (
    <AppShell title={t('overview')}>
      <section className="grid gap-4 lg:grid-cols-12">
        <RiskCard risk={risk} personName={spotlightPerson.data?.display_name} />

        <div className="grid min-w-0 grid-cols-1 gap-4 sm:grid-cols-2 lg:col-span-4 lg:grid-cols-1">
          <MetricTile label={t('deadAccounts')} value={deadValue}>
            {(body) =>
              canReadAudit ? (
                <Link to="/reports" search={{ report: 'inactive' }} className={TILE_CLASS}>
                  {body}
                </Link>
              ) : (
                <div className={TILE_CLASS}>{body}</div>
              )
            }
          </MetricTile>
          <MetricTile
            label={failuresLabel}
            value={failuresKnown ? formatNumber(failureWindow.count) : t('unknown')}
          >
            {(body) =>
              canReadRuns ? (
                <Link to="/runs" search={{ status: 'failed' }} className={TILE_CLASS}>
                  {body}
                </Link>
              ) : (
                <div className={TILE_CLASS}>{body}</div>
              )
            }
          </MetricTile>
        </div>
      </section>

      {riskGrant?.person_id && canReadAccess && canReadAudit && canReadPeople ? (
        <PersonHistory
          personId={riskGrant.person_id}
          personName={spotlightPerson.data?.display_name}
        />
      ) : null}

      <section className="overflow-hidden rounded-lg border border-border bg-card">
        <div className="flex items-center justify-between border-b border-border px-5 py-3">
          <h2 className="text-sm font-semibold text-foreground">{t('recentEvents')}</h2>
          {canReadRuns && (
            <Link to="/runs" className="text-xs text-primary hover:underline">
              {t('allRuns')}
            </Link>
          )}
        </div>
        <RecentActivity
          canRead={canReadRuns}
          pending={runs.isPending}
          failed={Boolean(runs.error)}
          groups={feedGroups}
        />
      </section>
    </AppShell>
  );
}

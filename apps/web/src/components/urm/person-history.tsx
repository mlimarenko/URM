import type { ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { api, type AccessGrant, type AuditEvent } from '@/api';
import { useSession } from '@/hooks/use-session';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { directoryLabel } from '@/lib/directory-label';
import { formatDateTime, formatNumber } from '@/lib/format';
import { auditActionLabel, directoryState } from '@/lib/vocabulary';
import { DataTable, type DataColumn } from './data-table';
import { Mono, Panel, PanelHeader, Pill } from './primitives';
import { EmptyState, ErrorState, NoPermission, SkeletonRows } from './states';

const HISTORY_PAGE_SIZE = 200;

function compactId(value: string): string {
  return value.length > 12 ? `${value.slice(0, 8)}…` : value;
}

function descendingEvents(items: readonly AuditEvent[]): AuditEvent[] {
  return [...items].sort((left, right) => {
    const leftTime = Date.parse(left.occurred_at);
    const rightTime = Date.parse(right.occurred_at);
    if (Number.isFinite(leftTime) && Number.isFinite(rightTime) && leftTime !== rightTime) {
      return rightTime - leftTime;
    }
    return right.id.localeCompare(left.id);
  });
}

function SummaryCount({ label, value }: Readonly<{ label: string; value: string }>) {
  return (
    <div className="min-w-0 rounded-md border border-border bg-muted/20 px-3 py-2">
      <dt className="truncate text-xs font-medium text-muted-foreground first-letter:uppercase">
        {label}
      </dt>
      <dd className="mt-1 text-lg font-semibold tabular-nums text-foreground">{value}</dd>
    </div>
  );
}

function GrantSummary({
  grants,
  language,
}: Readonly<{
  grants: readonly AccessGrant[];
  language: ReturnType<typeof useLanguage>['language'];
}>) {
  const t = useText();
  const outcomes = new Map<string, number>();
  for (const grant of grants) {
    const outcome = directoryState(grant, language).label;
    outcomes.set(outcome, (outcomes.get(outcome) ?? 0) + 1);
  }
  const entries = [...outcomes.entries()].sort(([left], [right]) => left.localeCompare(right));
  return (
    <dl className="mb-4 grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-5">
      <SummaryCount label={t('grantsTitle')} value={formatNumber(grants.length)} />
      {entries.map(([label, count]) => (
        <SummaryCount key={label} label={label} value={formatNumber(count)} />
      ))}
    </dl>
  );
}

function grantGroupLabel(grant: AccessGrant) {
  return (
    grant.group_name ??
    (grant.group_locator_dn
      ? directoryLabel(null, null, grant.group_locator_dn)
      : compactId(grant.group_external_id))
  );
}

function GrantTarget({ grant }: Readonly<{ grant: AccessGrant }>) {
  const t = useText();
  const group = grantGroupLabel(grant);
  const account =
    grant.account_login ??
    (grant.account_locator_dn ? directoryLabel(null, null, grant.account_locator_dn) : null);
  return (
    <div className="min-w-44">
      <span className="block font-medium text-foreground [overflow-wrap:anywhere]">{group}</span>
      {account ? (
        <span className="block text-xs text-muted-foreground [overflow-wrap:anywhere]">
          {t('accountLabel')}: {account}
        </span>
      ) : null}
      <details className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
        <summary className="cursor-pointer">{t('runTechnicalDetails')}</summary>
        <p>
          {t('directoryGroupLabel')}: {grant.group_external_id}
        </p>
        <p>
          {t('accountLabel')}: {grant.account_id}
        </p>
      </details>
    </div>
  );
}

function GrantOutcome({ grant }: Readonly<{ grant: AccessGrant }>) {
  const t = useText();
  const { language } = useLanguage();
  if (grant.write_in_flight) {
    return <Pill tone="warn">{t('accessEffectUnconfirmed')}</Pill>;
  }
  const outcome = directoryState(grant, language);
  return (
    <div className="min-w-32 space-y-1">
      <Pill tone={outcome.tone}>{outcome.label}</Pill>
      {outcome.detail ? (
        <p className="text-xs text-muted-foreground [overflow-wrap:anywhere]">{outcome.detail}</p>
      ) : null}
    </div>
  );
}

function buildGrantColumns({
  t,
  recipient,
}: Readonly<{
  t: ReturnType<typeof useText>;
  recipient: string;
}>): DataColumn<AccessGrant>[] {
  return [
    {
      id: 'requested',
      header: t('columnTime'),
      className: 'whitespace-nowrap tabular-nums',
      cell: (grant) => (
        <Mono>
          <time dateTime={grant.granted_at}>{formatDateTime(grant.granted_at)}</time>
        </Mono>
      ),
    },
    {
      id: 'recipient',
      header: t('grantNoticeTo'),
      cell: () => (
        <span className="text-sm text-foreground [overflow-wrap:anywhere]">{recipient}</span>
      ),
    },
    {
      id: 'grant',
      header: t('directoryGroupLabel'),
      cell: (grant) => <GrantTarget grant={grant} />,
    },
    {
      id: 'source',
      header: t('sourceLabel'),
      cell: (grant) => grant.source_name,
    },
    {
      id: 'actor',
      header: t('grantIssuedBy'),
      className: 'whitespace-nowrap',
      cell: (grant) =>
        grant.granted_by ? (
          <Pill tone="neutral">{grant.granted_by.display_name}</Pill>
        ) : (
          <span className="text-muted-foreground">{t('unknown')}</span>
        ),
    },
    {
      id: 'outcome',
      header: t('columnStatus'),
      cell: (grant) => <GrantOutcome grant={grant} />,
    },
    {
      id: 'revoked',
      header: t('accessRevokedAt'),
      className: 'whitespace-nowrap tabular-nums',
      cell: (grant) =>
        grant.revoked_at ? (
          <Mono>
            <time dateTime={grant.revoked_at}>{formatDateTime(grant.revoked_at)}</time>
          </Mono>
        ) : (
          <span className="text-muted-foreground">—</span>
        ),
    },
  ];
}

function buildAuditColumns({
  t,
  language,
  grants,
  canReadRuns,
}: Readonly<{
  t: ReturnType<typeof useText>;
  language: ReturnType<typeof useLanguage>['language'];
  grants: ReadonlyMap<string, AccessGrant>;
  canReadRuns: boolean;
}>): DataColumn<AuditEvent>[] {
  return [
    {
      id: 'time',
      header: t('columnTime'),
      className: 'whitespace-nowrap tabular-nums',
      cell: (event) => (
        <Mono>
          <time dateTime={event.occurred_at}>{formatDateTime(event.occurred_at)}</time>
        </Mono>
      ),
    },
    {
      id: 'event',
      header: t('columnEvent'),
      cell: (event) => {
        const grant = event.grant_id ? grants.get(event.grant_id) : undefined;
        return (
          <div className="space-y-1 text-sm [overflow-wrap:anywhere]">
            <p>{auditActionLabel(event.action, language)}</p>
            {grant && (
              <p className="text-xs text-muted-foreground">
                {grantGroupLabel(grant)} · {grant.source_name}
              </p>
            )}
            {canReadRuns && event.run_id && (
              <Link
                to="/runs/$id"
                params={{ id: event.run_id }}
                className="text-xs underline underline-offset-2"
              >
                {t('openRun')}
              </Link>
            )}
          </div>
        );
      },
    },
    {
      id: 'actor',
      header: t('columnActor'),
      className: 'whitespace-nowrap',
      cell: (event) =>
        event.actor ? (
          <Pill tone="neutral">{event.actor.display_name}</Pill>
        ) : (
          <Pill tone="unknown">{t(systemActions.has(event.action) ? 'system' : 'unknown')}</Pill>
        ),
    },
  ];
}

const systemActions = new Set([
  'access.grant.write_claimed',
  'access.grant.expired',
  'access.grant.applied',
  'access.grant.apply_failed',
  'access.grant.apply_preexisting',
  'access.grant.membership_removed',
  'access.grant.membership_remove_failed',
]);

export function PersonHistory({
  personId,
  personName,
}: Readonly<{
  personId: string;
  personName?: string | undefined;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const { can } = useSession();
  const canReadAccess = can('access.read');
  const canReadAudit = can('audit.read') && can('people.read');
  const canReadRuns = can('runs.read');

  const grants = useQuery({
    queryKey: ['grants', personId],
    queryFn: () => api.listGrants(personId),
    enabled: canReadAccess,
  });
  const targetEvents = useQuery({
    queryKey: ['person-history', personId, canReadRuns],
    queryFn: async () => {
      const page = await api.listAuditEvents({
        person_id: personId,
        limit: HISTORY_PAGE_SIZE,
        offset: 0,
      });
      return {
        items: descendingEvents(page.items),
        partial: page.total > page.items.length,
      };
    },
    enabled: canReadAccess && canReadAudit,
  });

  if (!canReadAccess) {
    return (
      <div id="person-history">
        <Panel ariaLabel={t('accessHistory')}>
          <PanelHeader title={t('accessHistory')} />
          <NoPermission permission="access.read" />
        </Panel>
      </div>
    );
  }

  const recipient = personName ?? compactId(personId);
  const personEventsLabel = `${t('auditEventsTitle')} · ${t('tablePerson')}: ${recipient}`;
  const grantColumns = buildGrantColumns({ t, recipient });
  const auditColumns = buildAuditColumns({
    t,
    language,
    canReadRuns,
    grants: new Map(grants.data?.map((grant) => [grant.id, grant])),
  });

  let grantContent: ReactNode;
  if (grants.isPending) grantContent = <SkeletonRows rows={4} />;
  else if (grants.error)
    grantContent = <ErrorState error={grants.error} onRetry={grants.refetch} />;
  else if (grants.data.length === 0)
    grantContent = <EmptyState title={t('accessNoMatches')} hint={t('accessNoMatchesHint')} />;
  else
    grantContent = (
      <DataTable
        id="person-history-grants"
        label={t('grantsTitle')}
        columns={grantColumns}
        data={grants.data}
        rowKey={(grant) => grant.id}
        rowLabel={(grant) => `${grantGroupLabel(grant)} · ${grant.id}`}
        showControls={false}
      />
    );

  let auditContent: ReactNode = null;
  if (canReadAudit) {
    if (targetEvents.isPending) auditContent = <SkeletonRows rows={2} />;
    else if (targetEvents.error)
      auditContent = (
        <ErrorState error={targetEvents.error} onRetry={targetEvents.refetch} compact />
      );
    else if (targetEvents.data.items.length === 0)
      auditContent = <EmptyState title={t('eventsEmpty')} />;
    else
      auditContent = (
        <>
          <DataTable
            id="person-history-events"
            label={personEventsLabel}
            columns={auditColumns}
            data={targetEvents.data.items}
            rowKey={(event) => event.id}
            rowLabel={(event) => auditActionLabel(event.action, language)}
            showControls={false}
          />
          {targetEvents.data.partial ? (
            <p className="mt-2 text-xs text-muted-foreground">{t('retentionHistoryMore')}</p>
          ) : null}
        </>
      );
  }

  return (
    <div id="person-history">
      <Panel ariaLabel={t('accessHistory')}>
        <PanelHeader title={t('accessHistory')} />
        {grants.isSuccess ? <GrantSummary grants={grants.data} language={language} /> : null}
        {grantContent}
        {canReadAudit ? (
          <section aria-label={personEventsLabel} className="mt-6 min-w-0">
            <h3 className="mb-2 text-sm font-semibold text-foreground [overflow-wrap:anywhere]">
              {personEventsLabel}
            </h3>
            {auditContent}
          </section>
        ) : null}
      </Panel>
    </div>
  );
}

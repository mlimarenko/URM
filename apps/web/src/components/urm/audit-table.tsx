import { Link } from '@tanstack/react-router';
import type { AuditEvent, Collection } from '@/api';
import { useText } from '@/i18n/messages';
import { useLanguage, type Language } from '@/i18n/context';
import { useSession } from '@/hooks/use-session';
import { formatDateTime, formatNumber } from '@/lib/format';
import { auditActor, auditTarget } from '@/lib/audit-target';
import { auditActionLabel, auditActionOptions } from '@/lib/vocabulary';
import type { serverTableState } from '@/lib/table-filters';
import { DataTable, type DataColumn } from './data-table';
import { Mono } from './primitives';
import { EmptyState } from './states';

function AuditTargetCell({ event }: Readonly<{ event: AuditEvent }>) {
  const { language } = useLanguage();
  const { can } = useSession();
  const target = auditTarget(event, language);
  const className = 'wrap-anywhere text-sm';
  if (target.kind === 'person' && can('people.read'))
    return (
      <Link
        to="/people/$id"
        params={{ id: target.id }}
        hash="person-history"
        className={`${className} text-primary hover:underline`}
      >
        {target.label}
      </Link>
    );
  if (target.kind === 'run' && can('runs.read'))
    return (
      <Link
        to="/runs/$id"
        params={{ id: target.id }}
        className={`${className} text-primary hover:underline`}
      >
        {target.label}
      </Link>
    );
  if (target.kind === 'process' && can('templates.publish'))
    return (
      <Link
        to="/processes/$name"
        params={{ name: target.name }}
        className={`${className} text-primary hover:underline`}
      >
        {target.label}
      </Link>
    );
  return <span className={className}>{target.label}</span>;
}

function AuditDetails({ event }: Readonly<{ event: AuditEvent }>) {
  const t = useText();
  const fields = [
    [t('auditCode'), event.action],
    [t('auditRawTarget'), event.target],
    [t('auditId'), event.id],
    [t('auditActorId'), event.actor?.subject],
  ];
  return (
    <dl className="grid gap-3 text-xs sm:grid-cols-2">
      {fields.map(([title, value]) =>
        value ? (
          <div key={title} className="min-w-0">
            <dt className="text-muted-foreground">{title}</dt>
            <dd className="select-text font-mono wrap-anywhere">{value}</dd>
          </div>
        ) : null,
      )}
    </dl>
  );
}

function buildAuditColumns({
  t,
  language,
}: Readonly<{ t: ReturnType<typeof useText>; language: Language }>): DataColumn<AuditEvent>[] {
  return [
    {
      id: 'time',
      header: t('columnTime'),
      required: true,
      filter: { kind: 'date' },
      className: 'whitespace-nowrap tabular-nums',
      cell: (event) => <Mono>{formatDateTime(event.occurred_at)}</Mono>,
    },
    {
      id: 'event',
      header: t('columnEvent'),
      filter: { kind: 'select', options: auditActionOptions(language) },
      cell: (event) => (
        <span className="text-sm text-foreground">{auditActionLabel(event.action, language)}</span>
      ),
    },
    {
      id: 'object',
      header: t('columnObject'),
      required: true,
      filter: { kind: 'text' },
      cell: (event) => <AuditTargetCell event={event} />,
    },
    {
      id: 'actor',
      header: t('columnActor'),
      filter: { kind: 'text' },
      cell: (event) => (
        <span className={event.actor ? 'text-foreground' : 'text-muted-foreground'}>
          {auditActor(event, language)}
        </span>
      ),
    },
  ];
}

export function AuditTable({
  collection,
  tableState,
  report = false,
}: Readonly<{
  collection: Collection<AuditEvent>;
  tableState: ReturnType<typeof serverTableState>;
  report?: boolean;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const columns = buildAuditColumns({ t, language });
  return (
    <DataTable
      id={report ? 'reports.events' : 'audit'}
      toolbar={
        report ? (
          <span className="text-sm text-muted-foreground">
            {t('reportsFound', { count: formatNumber(collection.total) })}
          </span>
        ) : null
      }
      label={t('auditEventsTitle')}
      columns={columns}
      data={collection.items}
      rowKey={(event) => event.id}
      rowLabel={(event) =>
        `${auditActionLabel(event.action, language)} · ${formatDateTime(event.occurred_at)} · ${auditTarget(event, language).label} · ${auditActor(event, language)}`
      }
      renderDetails={(event) => <AuditDetails event={event} />}
      emptyState={<EmptyState title={t('auditEmptyTitle')} hint={t('auditEmptyHint')} />}
      {...tableState}
    />
  );
}

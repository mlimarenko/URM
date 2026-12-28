import { useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { CalendarClock, UserMinus, UserCog, Users } from 'lucide-react';
import { api, type AccessEntry, type AccessGrant } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { useText, type MessageKey } from '@/i18n/messages';
import { useSession } from '@/hooks/use-session';
import {
  managementReasonLabel,
  observationLabel,
  type AccessSearch,
  type AccessView,
} from '@/lib/access-inventory';
import { humanText } from '@/lib/account-label';
import { formatDateTime, formatNumber } from '@/lib/format';
import { directoryState, grantStateLabel } from '@/lib/vocabulary';
import { useLanguage } from '@/i18n/context';
import { DEFAULT_PAGE_SIZE } from '@/lib/pagination';
import { encodeTableFilters, parseTableFilters, type TableFilters } from '@/lib/table-filters';
import { FilterSelect } from './list-controls';
import { DataTable, type DataColumn, type DataTablePagination } from './data-table';
import { RowActionBar, type RowInlineAction } from './row-actions';
import { AccessActionDialog, type Intent } from './access-row-actions';
import { DnValue, Panel, PanelHeader, Pill } from './primitives';
import { GrantNoticePolicyDetails, GrantNoticeSummary } from './grant-notice-policy';
import { GrantNoticeDeliveries } from './grant-notice-deliveries';
import { ProcessLaunchPicker } from './process-launch-picker';
import type { LaunchContext } from './process-launch-dialog';
import { EmptyState, NoPermission, QueryBoundary } from './states';

const REGISTRY_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const NIL_UUID = '00000000-0000-0000-0000-000000000000';

function registryId(id: string): boolean {
  return REGISTRY_UUID.test(id) && id !== NIL_UUID;
}

const VIEW_LABELS: Record<AccessView, MessageKey> = {
  all: 'accessAll',
  approaching: 'accessTabApproaching',
  attention: 'accessAttention',
  history: 'accessHistory',
};

function entryManageable(entry: AccessEntry): boolean {
  return (
    entry.management_available && Boolean(entry.account_external_id && entry.group_external_id)
  );
}

/** Raw directory identifiers stay out of the readable row and are shown on demand. */
function EntryDirectoryIds({ entry }: Readonly<{ entry: AccessEntry }>) {
  const t = useText();
  return (
    <details className="min-w-0 text-xs">
      <summary className="w-fit cursor-pointer rounded-sm py-2 text-muted-foreground focus-visible:outline-2 focus-visible:outline-ring">
        {t('runTechnicalDetails')}
      </summary>
      <dl className="grid min-w-0 gap-3 pt-2">
        <div>
          <dt className="text-muted-foreground">
            {t('accountLabel')} · {t('accessDirectoryId')}
          </dt>
          <dd>{entry.account_external_id ? <DnValue value={entry.account_external_id} /> : '—'}</dd>
          <dd>Locator DN: {entry.account_locator_dn ?? '—'}</dd>
        </div>
        <div>
          <dt className="text-muted-foreground">{t('accessDirectoryId')}</dt>
          <dd>{entry.group_external_id ? <DnValue value={entry.group_external_id} /> : '—'}</dd>
          <dd>Locator DN: {entry.group_locator_dn ?? '—'}</dd>
        </div>
      </dl>
    </details>
  );
}

function EntryNotices({ grant }: Readonly<{ grant: AccessGrant }>) {
  const t = useText();
  const [open, setOpen] = useState(false);
  return (
    <details
      className="min-w-0 text-xs"
      onToggle={(event) => {
        setOpen(event.currentTarget.open);
      }}
    >
      <summary className="w-fit cursor-pointer rounded-sm py-2 text-muted-foreground focus-visible:outline-2 focus-visible:outline-ring">
        {t('accessNoticeTitle')}
      </summary>
      {open ? (
        <div className="flex min-w-0 flex-col gap-3 pt-2">
          {grant.notice_policy ? (
            <>
              <GrantNoticeSummary policy={grant.notice_policy} />
              <GrantNoticePolicyDetails policy={grant.notice_policy} />
            </>
          ) : (
            <p>{t('grantNoticePolicyMissing')}</p>
          )}
          <GrantNoticeDeliveries grant={grant} />
        </div>
      ) : null}
    </details>
  );
}

function EntryHistory({ entry }: Readonly<{ entry: AccessEntry }>) {
  const t = useText();
  const { language } = useLanguage();
  const grant = entry.grant;
  const directory = grant ? directoryState(grant, language) : null;
  return (
    <div className="grid min-w-0 gap-6 border-l-2 border-border py-2 pl-4 text-sm lg:grid-cols-2">
      <div className="flex min-w-0 flex-col gap-3">
        <dl className="grid min-w-0 gap-3">
          <div>
            <dt className="text-xs text-muted-foreground">{t('accessInSource')}</dt>
            <dd>{t(observationLabel(entry))}</dd>
          </div>
          {entry.observed_at ? (
            <div className="text-xs text-muted-foreground">
              <dt className="sr-only">{t('accessInSource')}</dt>
              <dd>{t('accessObservedAt', { date: formatDateTime(entry.observed_at) })}</dd>
            </div>
          ) : null}

          {!entryManageable(entry) ? (
            <div>
              <dt>{t('accessReadOnlyShort')}</dt>
              <dd className="text-muted-foreground">
                {t(managementReasonLabel(entry.management_unavailable_reason))}
              </dd>
            </div>
          ) : null}
        </dl>
        <EntryDirectoryIds entry={entry} />
      </div>
      {grant ? (
        <div className="flex min-w-0 flex-col gap-2">
          <dl>
            <dt className="text-xs text-muted-foreground">{t('accessTermColumn')}</dt>
            <dd className="text-sm">
              <EntryTerm grant={grant} />
            </dd>
          </dl>
          {directory?.detail ? (
            <p className="rounded-md border border-danger/20 bg-danger/5 p-3 text-xs [overflow-wrap:anywhere]">
              {directory.detail}
            </p>
          ) : null}
          {grant.granted_by ? (
            <p>{t('accessGrantedBy', { name: grant.granted_by.display_name })}</p>
          ) : null}
          <ol className="flex flex-col gap-2 border-l border-border pl-4">
            {(
              [
                ['accessRequestedAt', grant.granted_at],
                ['accessAppliedAt', grant.apply_state === 'applied' ? grant.applied_at : null],
                ['accessRevokedAt', grant.revoked_at],
                ['accessRemovedAt', grant.membership_removed_at],
              ] as const
            ).map(([label, date]) =>
              date ? (
                <li key={label} className="flex flex-wrap justify-between gap-2">
                  <span>{t(label)}</span>
                  <time dateTime={date} className="text-muted-foreground">
                    {formatDateTime(date)}
                  </time>
                </li>
              ) : null,
            )}
          </ol>
          <EntryNotices grant={grant} />
        </div>
      ) : null}
    </div>
  );
}

function EntryTerm({ grant }: Readonly<{ grant: AccessGrant }>) {
  const t = useText();
  if (!grant.expires_at) return t('grantIndefinite');
  return t('grantRowUntil', { date: formatDateTime(grant.expires_at) });
}

function EntryStatus({ entry }: Readonly<{ entry: AccessEntry }>) {
  const t = useText();
  const { language } = useLanguage();
  const grant = entry.grant;
  const observation = observationLabel(entry);
  if (grant?.write_in_flight) return <Pill tone="warn">{t('accessEffectUnconfirmed')}</Pill>;
  if (
    grant &&
    (grant.apply_state === 'failed' ||
      grant.remove_error ||
      (grant.revoked_at && !grant.membership_removed_at) ||
      grant.apply_state === 'pending')
  ) {
    const state = directoryState(grant, language);
    return <Pill tone={state.tone}>{state.label}</Pill>;
  }
  return (
    <Pill tone={observation === 'accessPresent' ? 'ok' : 'unknown'}>
      {t(observation === 'accessPresent' ? 'accessPresentShort' : observation)}
    </Pill>
  );
}

function accessName(entry: AccessEntry): string {
  return humanText(entry.group_name) ?? '—';
}

type Text = ReturnType<typeof useText>;
type Language = ReturnType<typeof useLanguage>['language'];

/** Access-name cell: conflicting grants and an unconfirmed write stay visible. */
function accessNameCell(t: Text) {
  return (entry: AccessEntry): ReactNode => {
    const grant = entry.grant;
    const unowned = grant?.ownership === 'unknown' && grant.apply_state !== 'pending';
    return (
      <div className="min-w-40 space-y-1">
        <h4 className="font-medium">{accessName(entry)}</h4>
        {entry.active_grant_count > 1 ? (
          <p className="text-xs text-danger">
            {t('accessConflictingGrants', { count: entry.active_grant_count })}
          </p>
        ) : null}
        {unowned && !grant.revoked_at && !grant.write_in_flight ? (
          <p className="text-xs text-warn">{t('accessOwnershipUnknown')}</p>
        ) : null}
        {grant?.write_in_flight ? (
          <p className="text-xs text-warn">{t('accessWriteUnconfirmed')}</p>
        ) : null}
      </div>
    );
  };
}

/** Person cell: a link only when the reader may open people. */
function personCell(canReadPeople: boolean) {
  return (entry: AccessEntry): ReactNode =>
    canReadPeople ? (
      <Link
        to="/people/$id"
        params={{ id: entry.person_id }}
        className="inline-flex min-h-6 min-w-6 items-center font-medium hover:underline"
      >
        {humanText(entry.person_name) ?? '—'}
      </Link>
    ) : (
      (humanText(entry.person_name) ?? '—')
    );
}

function statusCell(language: Language) {
  return (entry: AccessEntry): ReactNode => (
    <div className="min-w-32 space-y-1">
      <EntryStatus entry={entry} />
      {entry.grant && entry.grant.state !== 'active' ? (
        <p
          className={
            entry.grant.state === 'expired' ? 'text-xs text-warn' : 'text-xs text-muted-foreground'
          }
        >
          {grantStateLabel(entry.grant.state, language)}
        </p>
      ) : null}
    </div>
  );
}

function termCell(entry: AccessEntry): ReactNode {
  return entry.grant ? <EntryTerm grant={entry.grant} /> : '—';
}

function canChange(entry: AccessEntry) {
  const { grant } = entry;
  return (
    entryManageable(entry) &&
    !entry.account_absent_since &&
    entry.active_grant_count <= 1 &&
    entry.observed &&
    !!humanText(entry.group_name) &&
    !!humanText(entry.account_name) &&
    (!grant ||
      (!grant.write_in_flight &&
        !grant.revoked_at &&
        grant.state === 'active' &&
        grant.apply_state === 'applied' &&
        grant.ownership !== 'unknown'))
  );
}

const reportDates = [
  { id: 'observed', label: 'reportsObserved', date: (entry: AccessEntry) => entry.observed_at },
  { id: 'granted', label: 'reportsGranted', date: (entry: AccessEntry) => entry.grant?.granted_at },
  { id: 'revoked', label: 'reportsRevoked', date: (entry: AccessEntry) => entry.grant?.revoked_at },
] as const;

function AccessTable({
  entries,
  scope,
  showPerson,
  showAccount = false,
  onLaunch,
  pagination,
  showControls = true,
  emptyState,
  filters,
  onFiltersChange,
  sources = [],
  revokeSelection = false,
}: Readonly<{
  entries: readonly AccessEntry[];
  scope?: string;
  showPerson: boolean;
  showAccount?: boolean;
  onLaunch?: ((context: LaunchContext) => void) | undefined;
  pagination?: DataTablePagination;
  showControls?: boolean;
  emptyState?: ReactNode;
  filters?: TableFilters | undefined;
  onFiltersChange?: ((filters: TableFilters) => void) | undefined;
  sources?: readonly { id: string; name: string }[];
  revokeSelection?: boolean;
}>) {
  const t = useText();
  const { can } = useSession();
  const { language } = useLanguage();
  const launchable = (entry: AccessEntry) =>
    (onLaunch !== undefined || revokeSelection) &&
    can('runs.start') &&
    entryManageable(entry) &&
    registryId(entry.account_id) &&
    registryId(entry.group_id);
  const [dialog, setDialog] = useState<{
    entries: AccessEntry[];
    intent: Intent;
    clear?: () => void;
  } | null>(null);
  const editable = (entry: AccessEntry) =>
    can('access.manage') && can('access.read') && launchable(entry) && canChange(entry);
  const expiryLabel = language === 'ru' ? 'Задать срок' : 'Set expiry';
  const revokeLabel = language === 'ru' ? 'Отозвать доступ' : 'Revoke access';
  const actionsCell = (entry: AccessEntry) => {
    if (!onLaunch || !launchable(entry) || revokeSelection) return null;
    const actions: RowInlineAction[] = [];
    if (editable(entry)) {
      const expiry = entry.grant?.expires_at ? t('accessRenewTitle') : expiryLabel;
      actions.push(
        {
          id: 'expiry',
          label: expiry,
          ariaLabel: `${expiry}: ${entry.group_name}`,
          icon: <CalendarClock className="size-4" />,
          onSelect: () => {
            setDialog({ entries: [entry], intent: 'expiry' });
          },
        },
        {
          id: 'revoke',
          label: revokeLabel,
          ariaLabel: `${revokeLabel}: ${entry.group_name}`,
          destructive: true,
          icon: <UserMinus className="size-4" />,
          onSelect: () => {
            setDialog({ entries: [entry], intent: 'revoke' });
          },
        },
      );
    }
    actions.push(
      {
        id: 'launch-account',
        label: t('accessLaunchAccountProcess'),
        icon: <UserCog className="size-4" />,
        onSelect: () => {
          onLaunch({
            kind: 'account',
            id: entry.account_id,
            label: humanText(entry.account_name) ?? '—',
          });
        },
      },
      {
        id: 'launch-group',
        label: t('accessLaunchGroupProcess'),
        icon: <Users className="size-4" />,
        onSelect: () => {
          onLaunch({ kind: 'group', id: entry.group_id, label: accessName(entry) });
        },
      },
    );
    return (
      <RowActionBar menuLabel={t('entityActions', { name: accessName(entry) })} inline={actions} />
    );
  };
  const columns: DataColumn<AccessEntry>[] = [
    {
      id: 'access',
      header: t('grantsTitle'),
      required: true,
      ...(onFiltersChange ? { filter: { kind: 'text' as const } } : {}),
      cell: accessNameCell(t),
    },
    ...(showPerson
      ? [
          {
            id: 'person',
            header: t('tablePerson'),
            required: true,
            ...(onFiltersChange ? { filter: { kind: 'text' as const } } : {}),
            cell: personCell(can('people.read')),
          },
        ]
      : []),
    {
      id: 'status',
      header: t('tableStatus'),
      required: true,
      ...(onFiltersChange
        ? {
            filter: {
              kind: 'select' as const,
              options: [
                { value: 'write_in_flight', label: t('accessEffectUnconfirmed') },
                { value: 'added', label: t('dirAdded') },
                { value: 'recorded', label: t('dirRecordedOnly') },
                { value: 'write_failed', label: t('dirWriteFailed') },
                { value: 'writing', label: t('dirWriting') },
                { value: 'unknown', label: t('dirUnknown') },
                { value: 'removed', label: t('dirRemoved') },
                { value: 'nothing_to_remove', label: t('dirNothingToRemove') },
                { value: 'removal_failed', label: t('dirRemovalFailed') },
                { value: 'awaiting_removal', label: t('dirAwaitingRemoval') },
                { value: 'account_absent', label: t('accessAccountAbsent') },
                { value: 'observation_unknown', label: t('accessObservationUnknown') },
                { value: 'unverified', label: t('accessUnverified') },
                { value: 'present', label: t('accessPresentShort') },
                { value: 'absent', label: t('accessAbsent') },
              ],
            },
          }
        : {}),
      cell: statusCell(language),
    },
    {
      id: 'account',
      header: t('accountLabel'),
      ...(onFiltersChange ? { filter: { kind: 'text' as const } } : {}),
      defaultHidden: !showAccount,
      cell: (entry) => humanText(entry.account_name) ?? '—',
    },
    {
      id: 'source',
      header: t('sourceLabel'),
      ...(onFiltersChange
        ? {
            filter: {
              kind: 'select' as const,
              options: sources.map((source) => ({ value: source.id, label: source.name })),
            },
          }
        : {}),
      defaultHidden: !revokeSelection && sources.length < 2,
      cell: (entry) => entry.source_name,
    },
    {
      id: 'term',
      header: t('accessTermColumn'),
      ...(onFiltersChange ? { filter: { kind: 'date' as const } } : {}),
      defaultHidden: !entries.some((entry) => entry.grant && !entry.grant.revoked_at),
      cell: termCell,
    },
    ...(showPerson
      ? reportDates.map(({ id, label, date }): DataColumn<AccessEntry> => ({
          id,
          header: t(label),
          filter: { kind: 'date' },
          defaultHidden: true,
          cell: (entry) => {
            const value = date(entry);
            return value ? formatDateTime(value) : '—';
          },
        }))
      : []),
    ...(!revokeSelection && entries.some(launchable)
      ? [
          {
            id: 'actions',
            header: t('tableActions'),
            required: true,
            className: 'w-px whitespace-nowrap text-right',
            cell: actionsCell,
          },
        ]
      : []),
  ];
  return (
    <>
      <DataTable
        selection={
          scope && entries.some(editable)
            ? {
                scope,
                eligible: editable,
                label: accessName,
                actions: (rows, clear) => (
                  <>
                    {!revokeSelection && (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          setDialog({ entries: rows, intent: 'expiry', clear });
                        }}
                      >
                        <CalendarClock />
                        {expiryLabel}
                      </Button>
                    )}
                    <Button
                      size="sm"
                      variant="outline"
                      className="text-danger"
                      onClick={() => {
                        setDialog({ entries: rows, intent: 'revoke', clear });
                      }}
                    >
                      <UserMinus />
                      {revokeLabel}
                    </Button>
                  </>
                ),
              }
            : false
        }
        id={showPerson ? 'access.report' : 'access.person'}
        label={t('grantsTitle')}
        data={entries}
        rowKey={(entry) => entry.grant?.id ?? entry.id}
        rowLabel={accessName}
        columns={columns}
        {...(onFiltersChange
          ? { columnFilters: filters ?? {}, onColumnFiltersChange: onFiltersChange }
          : {})}
        renderDetails={(entry) => <EntryHistory entry={entry} />}
        {...(pagination ? { pagination } : {})}
        showControls={showControls}
        emptyState={
          emptyState ?? <EmptyState title={t('accessNoMatches')} hint={t('accessNoMatchesHint')} />
        }
      />
      {dialog && (
        <AccessActionDialog
          entries={dialog.entries}
          intent={dialog.intent}
          onClose={() => {
            dialog.clear?.();
            setDialog(null);
          }}
        />
      )}
    </>
  );
}

export function AccessEntryRow({
  entry,
  showPerson,
  showAccount = false,
  onLaunch,
}: Readonly<{
  entry: AccessEntry;
  showPerson: boolean;
  showAccount?: boolean;
  onLaunch?: (context: LaunchContext) => void;
}>) {
  return (
    <AccessTable
      entries={[entry]}
      showPerson={showPerson}
      showAccount={showAccount}
      onLaunch={onLaunch}
      showControls={false}
    />
  );
}

function InventorySearch({
  value,
  onSearch,
  personScoped,
}: Readonly<{ value: string; onSearch: (q: string) => void; personScoped: boolean }>) {
  const t = useText();
  const [term, setTerm] = useState(value);
  return (
    <form
      className="flex min-w-0 gap-2 sm:col-span-2 lg:col-span-1"
      role="search"
      onSubmit={(event) => {
        event.preventDefault();
        onSearch(term.trim());
      }}
    >
      <Input
        aria-label={t(personScoped ? 'accessPersonSearch' : 'accessSearch')}
        placeholder={t(personScoped ? 'accessPersonSearch' : 'accessSearch')}
        value={term}
        maxLength={200}
        onChange={(event) => {
          setTerm(event.target.value);
        }}
        className="min-w-0 flex-1"
      />
      <Button variant="outline" type="submit">
        {t('search')}
      </Button>
    </form>
  );
}

export function AccessInventory({
  personId,
  heading,
  description,
  embedded = false,
  search,
  onSearchChange,
  revokeSelection = false,
}: Readonly<{
  personId?: string;
  heading?: string;
  description?: string;
  embedded?: boolean;
  search: AccessSearch;
  onSearchChange: (search: AccessSearch) => void;
  revokeSelection?: boolean;
}>) {
  const t = useText();
  const { can } = useSession();
  const [launchContext, setLaunchContext] = useState<LaunchContext | null>(null);
  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const view = search.view ?? 'all';
  const filters = search.filters;
  const query = useQuery({
    queryKey: ['access-inventory', personId, search, filters],
    queryFn: () =>
      api.listAccess({
        person_id: personId,
        source_id: search.source,
        view,
        q: search.q,
        filters,
        limit: pageSize,
        offset: (page - 1) * pageSize,
      }),
    enabled: can('access.read'),
  });
  const sources = query.data?.sources ?? [];
  if (!can('access.read')) return <NoPermission permission="access.read" />;
  return (
    <Panel
      ariaLabel={heading ?? t('grantsTitle')}
      className={embedded ? 'rounded-none border-0 bg-transparent p-0' : undefined}
    >
      <PanelHeader
        title={heading ?? t('grantsTitle')}
        subtitle={description}
        className={embedded || personId ? 'sr-only' : undefined}
      />
      <div className="flex flex-col gap-2 pb-4">
        <div className="grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-[minmax(0,1fr)_auto_auto]">
          <InventorySearch
            key={search.q ?? ''}
            personScoped={Boolean(personId)}
            value={search.q ?? ''}
            onSearch={(q) => {
              onSearchChange({ ...search, q: q || undefined, page: undefined });
            }}
          />
          <FilterSelect
            label={t('listMode')}
            className="w-full sm:w-full lg:w-auto"
            value={view}
            onChange={(value) => {
              onSearchChange({ ...search, view: value as AccessView, page: undefined });
            }}
            options={Object.entries(VIEW_LABELS).map(([value, label]) => ({
              value,
              label: t(label),
            }))}
          />
          {search.source || (!personId && sources.length > 1) ? (
            <FilterSelect
              label={t('allSources')}
              className="w-full sm:w-full lg:w-auto"
              value={search.source ?? 'all'}
              onChange={(source) => {
                onSearchChange({
                  ...search,
                  source: source === 'all' ? undefined : source,
                  page: undefined,
                });
              }}
              options={[
                { value: 'all', label: t('allSources') },
                ...sources.map((source) => ({ value: source.id, label: source.name })),
              ]}
            />
          ) : null}
        </div>
        {!personId && view === 'history' && (
          <p className="text-xs text-muted-foreground">{t('reportsHistoryHint')}</p>
        )}
        {query.data ? (
          <span className="text-xs text-muted-foreground" aria-live="polite">
            {t('accessFound', { count: formatNumber(query.data.total) })}
          </span>
        ) : null}
      </div>
      <QueryBoundary query={query} rows={5}>
        {(data) => (
          <AccessTable
            emptyState={
              !personId && (view !== 'all' || search.q || search.filters || search.source) ? (
                <div className="pb-4 text-center">
                  <EmptyState
                    title={t(
                      view === 'attention' && !search.q && !search.filters && !search.source
                        ? 'reportsAttentionEmpty'
                        : 'accessNoMatches',
                    )}
                    hint={t('accessNoMatchesHint')}
                  />
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => {
                      onSearchChange({ view: 'all' });
                    }}
                  >
                    {t('reportsShowAll')}
                  </Button>
                </div>
              ) : undefined
            }
            scope={JSON.stringify([personId, search])}
            entries={data.items}
            showPerson={!personId}
            showAccount={new Set(data.items.map((entry) => entry.account_id)).size > 1}
            onLaunch={setLaunchContext}
            filters={parseTableFilters(search.filters)}
            onFiltersChange={(next) => {
              onSearchChange({ ...search, filters: encodeTableFilters(next), page: undefined });
            }}
            sources={sources}
            revokeSelection={revokeSelection}
            pagination={{
              page,
              pageSize,
              total: data.total,
              disabled: query.isFetching,
              onPageChange: (next) => {
                onSearchChange({ ...search, page: next === 1 ? undefined : next });
              },
              onPageSizeChange: (size) => {
                onSearchChange({ ...search, pageSize: size, page: undefined });
              },
            }}
          />
        )}
      </QueryBoundary>
      {!revokeSelection && (
        <ProcessLaunchPicker
          open={launchContext !== null}
          {...(launchContext ? { context: launchContext } : {})}
          onOpenChange={(open) => {
            if (!open) setLaunchContext(null);
          }}
        />
      )}
    </Panel>
  );
}

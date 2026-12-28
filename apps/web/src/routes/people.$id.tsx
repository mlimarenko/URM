import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { createFileRoute, Link, useNavigate, useRouterState } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { toast } from 'sonner';
import { KeyRound, UserMinus, ChevronRight, Play } from 'lucide-react';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { directoryLabel } from '@/lib/directory-label';
import { RowActionBar, RowActions } from '@/components/urm/row-actions';
import { api, type ApiError, type PersonDetail } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DnValue, Mono, Panel, Pill } from '@/components/urm/primitives';
import { ErrorState, NoPermission, SkeletonRows } from '@/components/urm/states';
import { ConfirmDangerous } from '@/components/urm/confirm-dangerous';
import { AccessInventory } from '@/components/urm/access-inventory';
import { ListTabs } from '@/components/urm/list-controls';
import { accountLoginLabel, humanText } from '@/lib/account-label';
import { PersonGrantDialog } from '@/components/urm/person-grant-dialog';
import { PersonHistory } from '@/components/urm/person-history';
import { ProcessLaunchPicker } from '@/components/urm/process-launch-picker';
import type { LaunchContext } from '@/components/urm/process-launch-dialog';
import { useSession } from '@/hooks/use-session';
import { documentLanguage, translate, useText } from '@/i18n/messages';
import { formatDate, formatDateTime } from '@/lib/format';
import {
  accessSearch,
  canGrantToAccount,
  managementReasonLabel,
  type AccessSearch,
  type AccessView,
} from '@/lib/access-inventory';

type PersonAccessSearch = Omit<AccessSearch, 'view'> & { access?: AccessView | undefined };

export const Route = createFileRoute('/people/$id')({
  validateSearch: (search: Record<string, unknown>): PersonAccessSearch => {
    const { view, ...filters } = accessSearch({ ...search, view: search.access });
    return { ...filters, access: view };
  },
  head: () => ({
    meta: [
      { title: translate('metaPersonTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaPersonDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaPersonTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaPersonOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: PersonPage,
});

function PersonActions({
  onGrant,
  retired,
  retryable,
  canStartProcess,
  canManage,
  onRetire,
  onStartProcess,
}: Readonly<{
  onGrant?: (() => void) | undefined;
  retired: boolean;
  retryable: boolean;
  canStartProcess: boolean;
  canManage: boolean;
  onRetire: () => void;
  onStartProcess: () => void;
}>) {
  const t = useText();
  return (
    <div className="flex flex-wrap items-center gap-2">
      {onGrant ? (
        <Button onClick={onGrant}>
          <KeyRound aria-hidden="true" /> {t('grantAccess')}
        </Button>
      ) : null}
      {canStartProcess ? (
        <Button variant={onGrant ? 'outline' : 'default'} onClick={onStartProcess}>
          {t('accessLaunchProcess')}
        </Button>
      ) : null}
      {canManage && (!retired || retryable) ? (
        <RowActions
          label={t('personMore')}
          items={[
            {
              label: t(retired ? 'retryOffboarding' : 'retire'),
              onSelect: onRetire,
              destructive: !retired,
              icon: <UserMinus className="size-4" aria-hidden="true" />,
            },
          ]}
        />
      ) : null}
    </div>
  );
}

function OffboardingPanel({
  retirement,
  canReadRuns,
}: Readonly<{
  retirement: NonNullable<PersonDetail['retirement']>;
  canReadRuns: boolean;
}>) {
  const t = useText();
  const offboarding = retirement.offboarding;
  if (!offboarding) return null;
  let tone: 'ok' | 'danger' | 'warn' = 'warn';
  let label = t('offboardingRunning');
  if (offboarding.state === 'completed') {
    tone = 'ok';
    label = t('offboardingCompleted');
  }
  if (offboarding.state === 'failed') {
    tone = 'danger';
    label = t('offboardingFailed');
  }
  return (
    <Panel className="flex flex-wrap items-center gap-3 p-4">
      <h2 className="text-sm font-semibold">{t('offboardingLabel')}</h2>
      <Pill tone={tone}>{label}</Pill>
      {offboarding.run_id && canReadRuns ? (
        <Link
          to="/runs/$id"
          params={{ id: offboarding.run_id }}
          className="text-sm text-primary hover:underline"
        >
          {t('openRun')}
        </Link>
      ) : (
        <Mono>{t('runNotCreated')}</Mono>
      )}
    </Panel>
  );
}

function attributeLabel(key: string, t: ReturnType<typeof useText>): string {
  switch (key) {
    case 'login':
      return t('attrLogin');
    case 'mail':
    case 'email':
      return t('attrMail');
    case 'display_name':
      return t('attrDisplayName');
    case 'gidNumber':
    case 'gid_number':
      return t('attrGidNumber');
    case 'manager':
      return t('attrManager');
    case 'last_login_at':
      return t('attrLastLogin');
    case 'password_changed_at':
      return t('attrPasswordChanged');
    case 'account_expires_at':
      return t('attrAccountExpires');
    case 'locked_at':
      return t('attrLocked');
    case 'bad_password_count':
      return t('attrBadPasswordCount');
    case 'password_must_change':
      return t('attrPasswordMustChange');
    case 'created_at':
      return t('attrCreatedAt');
    case 'changed_at':
      return t('attrChangedAt');
    case 'disabled':
      return t('attrDisabled');
    default:
      return key;
  }
}

function formatAttributeValue(val: unknown, t: ReturnType<typeof useText>): string {
  if (val === null || val === undefined) return '—';
  if (Array.isArray(val)) return val.join(', ');
  if (typeof val === 'boolean') return t(val ? 'yes' : 'no');
  if (typeof val === 'number') return String(val);
  if (typeof val === 'string' && /^\d{4}-\d{2}-\d{2}T/.test(val)) {
    const date = new Date(val);
    if (!Number.isNaN(date.getTime())) return formatDateTime(val);
  }
  if (typeof val === 'string') return val;
  return JSON.stringify(val);
}

function AccountGroups({
  account,
  onLaunch,
}: Readonly<{
  account: PersonDetail['accounts'][number];
  onLaunch: ((context: LaunchContext) => void) | undefined;
}>) {
  const t = useText();
  const [query, setQuery] = useState('');
  const needle = query.trim().toLowerCase();
  const rows = account.groups.map((group) => ({
    ...group,
    name:
      humanText(directoryLabel(null, group.locator_dn ?? group.external_id)) ??
      t('directoryGroupLabel'),
  }));
  const matches = rows.filter((group) => group.name.toLowerCase().includes(needle));
  const columns: DataColumn<(typeof rows)[number]>[] = [
    {
      id: 'group',
      header: t('directoryGroupLabel'),
      required: true,
      className: 'min-w-0 max-sm:px-1.5',
      cell: (group) => <span className="font-medium">{group.name}</span>,
    },
  ];
  if (onLaunch)
    columns.push({
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px min-w-0 text-right max-sm:px-1',
      cell: (group) => (
        <RowActionBar
          menuLabel={t('tableActions')}
          inline={[
            {
              id: 'launch',
              label: t('accessLaunchProcess'),
              ariaLabel: `${t('accessLaunchProcess')} — ${group.name} (${account.source_name})`,
              icon: <Play className="size-4" aria-hidden="true" />,
              onSelect: () => {
                onLaunch({ kind: 'group', id: group.id, label: group.name });
              },
            },
          ]}
        />
      ),
    });
  return (
    <section className="mt-4 min-w-0 space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-medium">
          {t('accountGroupsTitle')}{' '}
          <span className="text-muted-foreground">
            {needle ? `${String(matches.length)} / ` : ''}
            {rows.length}
          </span>
        </h3>
        <Input
          type="search"
          className="sm:max-w-64"
          aria-label={`${t('pickerGroupsSearchLabel')}: ${account.source_name}`}
          placeholder={t('groupSearchPlaceholder')}
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
          }}
        />
      </div>
      <DataTable
        id="person.account-groups"
        label={`${t('accountGroupsTitle')}: ${account.source_name}`}
        columns={columns}
        data={matches}
        rowKey={(group) => group.id}
        rowLabel={(group) => group.name}
        showControls={false}
        emptyState={t('pickerGroupsEmpty')}
        renderDetails={(group) => (
          <div className="text-xs wrap-anywhere">
            External ID: {group.external_id} · Locator DN: {group.locator_dn ?? '—'}
          </div>
        )}
      />
    </section>
  );
}

function AccountsPanel({
  accounts,
  createdAt,
  canStartProcess,
  canStartGroupProcess,
  onStartProcess,
}: Readonly<{
  accounts: PersonDetail['accounts'];
  createdAt: string;
  canStartProcess: boolean;
  canStartGroupProcess: boolean;
  onStartProcess: (context: LaunchContext) => void;
}>) {
  const t = useText();
  return (
    <Panel>
      <details className="group" open={accounts.some((account) => Boolean(account.absent_since))}>
        <summary className="flex min-h-8 cursor-pointer list-none items-center gap-2 rounded-sm focus-visible:outline-2 focus-visible:outline-ring">
          <ChevronRight
            className="size-3.5 text-muted-foreground group-open:rotate-90"
            aria-hidden="true"
          />
          <h2 className="text-sm font-semibold">{t('accountsTitle')}</h2>
          <span className="text-xs text-muted-foreground">{accounts.length}</span>
        </summary>
        <p className="pb-2 text-sm text-muted-foreground">
          {t('inUrmSince', { date: formatDate(createdAt) })}
        </p>
        {accounts.length ? (
          <div className="space-y-4">
            {accounts.map((account) => (
              <div key={account.id} className="min-w-0 border-t border-border pt-3">
                <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 pb-2.5">
                  <div className="flex min-w-0 flex-wrap items-center gap-2">
                    <span className="text-sm font-semibold text-foreground wrap-anywhere">
                      {account.source_name}
                    </span>
                    <Pill tone={account.absent_since ? 'danger' : 'ok'}>
                      {account.absent_since
                        ? t('absentSince', { date: formatDate(account.absent_since) })
                        : t('presentPill')}
                    </Pill>
                    {account.attributes.disabled === true ? (
                      <Pill tone="danger">{t('accountDisabledBadge')}</Pill>
                    ) : null}
                  </div>
                  <div className="flex min-w-0 flex-wrap items-center gap-2">
                    <span className="max-w-prose text-xs text-muted-foreground">
                      {t(
                        account.management_available
                          ? 'accessWriteAvailable'
                          : managementReasonLabel(account.management_unavailable_reason),
                      )}
                    </span>
                    {canStartProcess ? (
                      <Button
                        size="sm"
                        variant="outline"
                        aria-label={`${t('accessLaunchProcess')} — ${account.source_name} ${accountLoginLabel(account) ?? t('accountLabel')}`}
                        onClick={() => {
                          onStartProcess({
                            kind: 'account',
                            id: account.id,
                            label: `${account.source_name} · ${accountLoginLabel(account) ?? t('accountLabel')}`,
                          });
                        }}
                      >
                        {t('accessLaunchProcess')}
                      </Button>
                    ) : null}
                  </div>
                </div>

                <details className="mt-2.5 text-xs text-muted-foreground">
                  <summary className="cursor-pointer">{t('runTechnicalDetails')}</summary>
                  <span className="text-xs font-medium text-muted-foreground">
                    {t('accountLabel')} — External ID:
                  </span>
                  <div className="mt-0.5">
                    <DnValue value={account.external_id} />
                  </div>
                  <div className="text-xs [overflow-wrap:anywhere]">
                    Locator DN: {account.locator_dn ?? '—'}
                  </div>
                </details>

                {Object.keys(account.attributes).length > 0 ? (
                  <div className="mt-3">
                    <span className="text-xs font-medium text-muted-foreground">
                      {t('accountAttributesTitle')}:
                    </span>
                    <div className="mt-1.5 grid gap-2 rounded-md border border-border/70 bg-muted/10 p-3 sm:grid-cols-2 lg:grid-cols-3">
                      {Object.entries(account.attributes).map(([key, val]) => (
                        <div key={key} className="min-w-0">
                          <dt className="text-xs font-medium text-muted-foreground [overflow-wrap:anywhere]">
                            {attributeLabel(key, t)}
                          </dt>
                          <dd className="mt-0.5 text-xs font-mono text-foreground [overflow-wrap:anywhere]">
                            {key === 'mail' || key === 'email' ? (
                              <a
                                href={`mailto:${formatAttributeValue(val, t)}`}
                                className="text-primary hover:underline"
                              >
                                {formatAttributeValue(val, t)}
                              </a>
                            ) : (
                              formatAttributeValue(val, t)
                            )}
                          </dd>
                        </div>
                      ))}
                    </div>
                  </div>
                ) : null}

                {account.groups.length > 0 && (
                  <AccountGroups
                    account={account}
                    onLaunch={canStartGroupProcess ? onStartProcess : undefined}
                  />
                )}
              </div>
            ))}
          </div>
        ) : (
          <p className="text-sm text-muted-foreground">{t('noAccounts')}</p>
        )}
      </details>
    </Panel>
  );
}

function RetirementConfirmDialog({
  person,
  open,
  onOpenChange,
  reason,
  onReasonChange,
  pending,
  onConfirm,
}: Readonly<{
  person: PersonDetail;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  reason: string;
  onReasonChange: (reason: string) => void;
  pending: boolean;
  onConfirm: () => void;
}>) {
  const t = useText();
  const retired = Boolean(person.retirement);
  return (
    <ConfirmDangerous
      open={open}
      onOpenChange={onOpenChange}
      title={retired ? t('retryOffboardingTitle') : t('retireConfirmTitle')}
      description={
        retired
          ? t('offboardingRetryDescription', { name: person.display_name })
          : t('retireDescription', { name: person.display_name })
      }
      confirmWord={retired ? t('retryConfirmWord') : t('retireConfirmWord')}
      confirmLabel={retired ? t('retryOffboardingConfirmLabel') : t('retireConfirmLabel')}
      pending={pending}
      consequences={
        retired
          ? [t('retryOffboardingConsequence1'), t('retryOffboardingConsequence2')]
          : [t('retireConsequence1'), t('retireConsequence2'), t('retireConsequence3')]
      }
      extra={
        retired ? undefined : (
          <label className="block">
            <span className="text-xs font-medium text-muted-foreground">
              {t('retireReasonLabel')}
            </span>
            <Input
              value={reason}
              maxLength={500}
              onChange={(event) => {
                onReasonChange(event.target.value);
              }}
              className="mt-1 w-full text-sm"
            />
          </label>
        )
      }
      onConfirm={onConfirm}
    />
  );
}

function personSubtitle(data: PersonDetail, t: ReturnType<typeof useText>): string {
  const isAccountDisabled = data.accounts.some((a) => a.attributes.disabled === true);
  return [
    data.primary_source_name,
    isAccountDisabled ? t('accountDisabledInSource') : null,
    data.retirement ? t('retiredOn', { date: formatDate(data.retirement.retired_at) }) : null,
    data.retirement?.reason,
  ]
    .filter(Boolean)
    .join(' · ');
}

function retirementMessage(
  person: PersonDetail | undefined,
  t: ReturnType<typeof useText>,
): string {
  return t(person?.retirement ? 'offboardingRetryRequested' : 'retirementStarted');
}

function PersonPage() {
  const { id } = Route.useParams();
  return <PersonCard key={id} id={id} />;
}

function PersonCard({ id }: Readonly<{ id: string }>) {
  const t = useText();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [retireOpen, setRetireOpen] = useState(false);
  const showHistory = useRouterState({
    select: (state) => state.location.hash === 'person-history',
  });
  const [grantFor, setGrantFor] = useState<string | null>(null);
  const [launchContext, setLaunchContext] = useState<LaunchContext | null>(null);
  const [reason, setReason] = useState('');

  const person = useQuery({
    queryKey: ['people', id],
    queryFn: () => api.getPerson(id),
    enabled: can('people.read'),
  });

  const invalidate = () => {
    void queryClient.invalidateQueries({ queryKey: ['access-inventory'] });
    void queryClient.invalidateQueries({ queryKey: ['grants', id] });
    void queryClient.invalidateQueries({ queryKey: ['people', id] });
  };

  const retire = useMutation({
    mutationFn: () => api.retirePerson(id, reason || undefined),
    onSuccess: () => {
      toast.success(retirementMessage(person.data, t));
      setRetireOpen(false);
      invalidate();
    },
    onError: (error: ApiError) => toast.error(error.message),
  });

  if (!can('people.read')) {
    return (
      <AppShell title={t('personCardTitle')}>
        <NoPermission permission="people.read" />
      </AppShell>
    );
  }

  if (person.isPending) {
    return (
      <AppShell title={t('personCardTitle')}>
        <Panel>
          <SkeletonRows rows={8} />
        </Panel>
      </AppShell>
    );
  }

  if (person.error) {
    return (
      <AppShell title={t('personCardTitle')}>
        <Panel>
          <ErrorState error={person.error} onRetry={person.refetch} />
        </Panel>
      </AppShell>
    );
  }

  const data = person.data;
  const retired = Boolean(data.retirement);
  const grantPermission =
    !retired && !data.disabled && can('runs.start') && can('access.manage') && can('access.read');
  const canGrant = grantPermission && data.accounts.some(canGrantToAccount);
  const subtitle = personSubtitle(data, t);

  return (
    <AppShell
      title={data.display_name}
      backTo="/people"
      subtitle={subtitle}
      actions={
        <PersonActions
          onGrant={
            canGrant
              ? () => {
                  setGrantFor(data.id);
                }
              : undefined
          }
          retired={retired}
          retryable={data.retirement?.offboarding?.state === 'failed'}
          canStartProcess={can('runs.start')}
          onStartProcess={() => {
            setLaunchContext({ kind: 'person', id: data.id, label: data.display_name });
          }}
          canManage={can('people.manage')}
          onRetire={() => {
            setRetireOpen(true);
          }}
        />
      }
    >
      {data.retirement ? (
        <OffboardingPanel retirement={data.retirement} canReadRuns={can('runs.read')} />
      ) : null}

      {can('access.read') && (
        <ListTabs<'access' | 'history'>
          value={showHistory ? 'history' : 'access'}
          onChange={(next) =>
            void navigate({
              search: true,
              hash: next === 'history' ? 'person-history' : '',
              resetScroll: false,
            })
          }
          items={[
            { value: 'access', label: t('grantsTitle') },
            { value: 'history', label: t('accessHistory') },
          ]}
        />
      )}
      {showHistory && can('access.read') ? (
        <PersonHistory personId={data.id} personName={data.display_name} />
      ) : (
        <>
          {grantPermission && !canGrant && (
            <p className="mb-3 text-sm text-muted-foreground">
              {data.accounts.length
                ? t(managementReasonLabel(data.accounts[0]?.management_unavailable_reason ?? null))
                : t('grantNoAccounts')}
            </p>
          )}
          <AccessInventory
            personId={id}
            search={{
              filters: search.filters,
              q: search.q,
              page: search.page,
              pageSize: search.pageSize,
              source: search.source,
              view: search.access,
            }}
            onSearchChange={({ view, ...filters }) => {
              void navigate({ search: { ...filters, access: view } });
            }}
          />
        </>
      )}
      {canGrant && grantFor === data.id ? (
        <PersonGrantDialog
          key={data.id}
          person={data}
          onClose={() => {
            setGrantFor(null);
          }}
        />
      ) : null}

      <AccountsPanel
        accounts={data.accounts}
        createdAt={data.created_at}
        canStartProcess={can('runs.start')}
        canStartGroupProcess={can('runs.start') && can('access.manage')}
        onStartProcess={setLaunchContext}
      />

      <ProcessLaunchPicker
        open={launchContext !== null}
        {...(launchContext ? { context: launchContext } : {})}
        onOpenChange={(open) => {
          if (!open) setLaunchContext(null);
        }}
      />
      <RetirementConfirmDialog
        person={data}
        open={retireOpen}
        onOpenChange={setRetireOpen}
        reason={reason}
        onReasonChange={setReason}
        pending={retire.isPending}
        onConfirm={() => {
          retire.mutate();
        }}
      />
    </AppShell>
  );
}

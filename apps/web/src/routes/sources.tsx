import { Button } from '@/components/ui/button';
import { createFileRoute, Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { toast } from 'sonner';
import { Plug, Plus, RefreshCw } from 'lucide-react';
import { api, ApiError, type Provider, type Source, type ResourceErrorCode } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { RowActions, type RowAction } from '@/components/urm/row-actions';
import { Mono, Panel, Pill, type Tone } from '@/components/urm/primitives';
import { EmptyState, NoPermission, QueryBoundary } from '@/components/urm/states';
import { ConfirmDangerous } from '@/components/urm/confirm-dangerous';
import { useSession } from '@/hooks/use-session';
import { useSourceCatalog } from '@/hooks/use-source-catalog';
import { useSectionTitle } from '@/navigation';
import { documentLanguage, translate, useText, type MessageKey } from '@/i18n/messages';
import { useLanguage, type Language } from '@/i18n/context';
import { sourceTypeLabel } from '@/lib/vocabulary';
import { formatDateTime } from '@/lib/format';
import { SourceDialog } from '@/components/urm/source-dialog';
import { serverColumnFilters, validateTableSearch } from '@/lib/table-filters';

export { SourceDialog };

export const Route = createFileRoute('/sources')({
  validateSearch: validateTableSearch,
  head: () => ({
    meta: [
      { title: translate('metaSourcesTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaSourcesDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaSourcesTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaSourcesOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: SourcesRoute,
});

function SourcesRoute() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  return pathname === '/sources' || pathname === '/sources/' ? <SourcesPage /> : <Outlet />;
}

type ProbeState = 'pending' | 'ok' | 'failed' | ResourceErrorCode;

/** Probe failures are named by the API error code; unknown codes fall back to a plain failure. */
const PROBE_ERROR_LABELS: Partial<Record<ResourceErrorCode, MessageKey>> = {
  permission_denied: 'noPermission',
  unsupported: 'resourceErrorUnsupported',
  unavailable: 'resourceErrorUnavailable',
  timeout: 'resourceErrorTimeout',
  not_found: 'resourceErrorNotFound',
  identity_mismatch: 'resourceErrorIdentity',
  invalid_provider_response: 'resourceErrorInvalidResponse',
};

/** One owner for the probe text: the pill and the filter facet show the same state. */
function probeLabel(probe: ProbeState | undefined, t: ReturnType<typeof useText>): string {
  if (!probe) return t('sourceNotProbed');
  if (probe === 'pending') return t('sourceProbing');
  if (probe === 'ok') return t('sourceResponds');
  if (probe === 'failed') return t('loadFailed');
  return t(PROBE_ERROR_LABELS[probe] ?? 'loadFailed');
}

function probeTone(probe: ProbeState | undefined): Tone {
  if (!probe) return 'unknown';
  if (probe === 'pending') return 'warn';
  if (probe === 'ok') return 'ok';
  return 'danger';
}

function probeFailure(error: unknown): ProbeState {
  if (!(error instanceof ApiError)) return 'failed';
  if (error.code) return error.code;
  return error.status === 403 ? 'permission_denied' : 'failed';
}

function SourceProbeStatus({ probe }: Readonly<{ probe: ProbeState | undefined }>) {
  const t = useText();
  return (
    <Pill tone={probeTone(probe)} pulse={probe === 'pending'}>
      {probeLabel(probe, t)}
    </Pill>
  );
}

function buildSourceColumns({
  t,
  language,
  providerFor,
  resourcesAvailable,
  canProbeSource,
  probes,
  syncPending,
  onConfigure,
  onProbe,
  onSync,
  onDelete,
}: Readonly<{
  t: ReturnType<typeof useText>;
  language: Language;
  providerFor: (source: Source) => Provider | undefined;
  resourcesAvailable: (source: Source) => boolean | undefined;
  canProbeSource: (source: Source) => boolean;
  probes: Record<string, ProbeState>;
  syncPending: boolean;
  onConfigure: (source: Source) => void;
  onProbe: (source: Source) => void;
  onSync: (source: Source) => void;
  onDelete: (source: Source) => void;
}>): DataColumn<Source>[] {
  return [
    {
      id: 'source',
      header: t('sourceLabel'),
      required: true,
      getSortValue: (source) => source.name,
      getFilterValue: (source) =>
        [
          source.name,
          sourceTypeLabel(source.kind, language, providerFor(source)?.config_schema.title),
        ].join(' '),
      filter: { kind: 'text' },
      cell: (source) => (
        <div className="flex min-w-0 flex-col gap-1">
          <span className="text-sm text-foreground [overflow-wrap:anywhere]">{source.name}</span>
          <span className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
            {sourceTypeLabel(source.kind, language, providerFor(source)?.config_schema.title)}
            {source.can_create_person ? t('sourceCreatable') : ''}
          </span>
          {source.requires_person_approval ? (
            <Pill tone="brand" className="w-fit">
              {t('sourceApprovalBadge')}
            </Pill>
          ) : null}
        </div>
      ),
    },
    {
      id: 'probe',
      header: t('sourceProbeLabel'),
      className: 'whitespace-nowrap',
      getFilterValue: (source) =>
        canProbeSource(source) ? probeLabel(probes[source.name], t) : undefined,
      filter: { kind: 'select' },
      cell: (source) =>
        canProbeSource(source) ? <SourceProbeStatus probe={probes[source.name]} /> : <Mono>—</Mono>,
    },
    {
      id: 'sync',
      header: t('workflowSyncSource'),
      getSortValue: (source) =>
        source.sync_requested_at ? Date.parse(source.sync_requested_at) : null,
      getFilterValue: (source) => (source.sync_requested_at ? 'queued' : 'idle'),
      filter: {
        kind: 'select',
        options: [
          { value: 'queued', label: t('sourceQueued') },
          { value: 'idle', label: t('sourceSyncNotRequested') },
        ],
      },
      cell: (source) => (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-xs text-muted-foreground">
            {source.sync_requested_at
              ? t('sourceSyncRequestedAt', { date: formatDateTime(source.sync_requested_at) })
              : t('sourceSyncNotRequested')}
          </span>
          {source.sync_requested_at ? <Pill tone="warn">{t('sourceQueued')}</Pill> : null}
        </div>
      ),
    },
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'whitespace-nowrap',
      cell: (source) => (
        <div className="flex flex-wrap items-center justify-end gap-2">
          <ResourcesAction source={source} available={resourcesAvailable(source)} t={t} />
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              onConfigure(source);
            }}
          >
            {t('sourceConfigure')}
          </Button>
          <RowActions
            label={t('entityActions', { name: source.name })}
            items={sourceActions(source, {
              t,
              probes,
              syncPending,
              canProbe: canProbeSource(source),
              onProbe,
              onSync,
              onDelete,
            })}
          />
        </div>
      ),
    },
  ];
}

/** The provider decides whether the resource workspace exists at all for this source. */
function ResourcesAction({
  source,
  available,
  t,
}: Readonly<{ source: Source; available: boolean | undefined; t: ReturnType<typeof useText> }>) {
  if (available) {
    return (
      <Button asChild variant="outline" size="sm">
        <Link to="/sources/$name" params={{ name: source.name }}>
          {t('resourcesTitle')}
        </Link>
      </Button>
    );
  }
  if (available === false) {
    return <span className="text-xs text-muted-foreground">{t('resourcesUnsupported')}</span>;
  }
  return null;
}

function sourceActions(
  source: Source,
  {
    t,
    probes,
    syncPending,
    canProbe,
    onProbe,
    onSync,
    onDelete,
  }: Readonly<{
    t: ReturnType<typeof useText>;
    probes: Record<string, ProbeState>;
    syncPending: boolean;
    canProbe: boolean;
    onProbe: (source: Source) => void;
    onSync: (source: Source) => void;
    onDelete: (source: Source) => void;
  }>,
): RowAction[] {
  const items: RowAction[] = [];
  if (canProbe) {
    items.push({
      label: t('sourceCheck'),
      disabled: probes[source.name] === 'pending',
      onSelect: () => {
        onProbe(source);
      },
      icon: <Plug className="size-3.5" aria-hidden="true" />,
    });
  }
  items.push(
    {
      label: source.sync_requested_at ? t('sourceQueued') : t('sourceSynchronize'),
      disabled: syncPending || Boolean(source.sync_requested_at),
      onSelect: () => {
        onSync(source);
      },
      icon: <RefreshCw className="size-3.5" aria-hidden="true" />,
    },
    {
      label: t('sourceDelete'),
      destructive: true,
      onSelect: () => {
        onDelete(source);
      },
    },
  );
  return items;
}

function SourcesPage() {
  const title = useSectionTitle('/sources');
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const t = useText();
  const { language } = useLanguage();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [dialogSource, setDialogSource] = useState<Source | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<Source | null>(null);
  const [probes, setProbes] = useState<Record<string, ProbeState>>({});

  const { sources, providers } = useSourceCatalog(can);

  const sync = useMutation({
    mutationFn: (source: Source) => api.syncSource(source.name),
    onSuccess: () => {
      toast.success(t('sourceSyncRequested'));
      void queryClient.invalidateQueries({ queryKey: ['sources'] });
      void queryClient.invalidateQueries({ queryKey: ['runs'] });
    },
    onError: (error: ApiError) =>
      toast.error(error.status === 409 ? t('sourceSyncConflict') : t('sourceSyncFailed')),
  });

  const test = async (source: Source) => {
    setProbes((prev) => ({ ...prev, [source.name]: 'pending' }));
    try {
      const ticket = await api.readResource(source.name, { kind: 'probe', source_id: source.id });
      setProbes((prev) => ({
        ...prev,
        [source.name]:
          ticket.status === 'succeeded' &&
          ticket.result &&
          'status' in ticket.result &&
          Object.is(ticket.result.status, 'ok')
            ? 'ok'
            : (ticket.error?.code ?? 'invalid_provider_response'),
      }));
    } catch (error) {
      setProbes((prev) => ({ ...prev, [source.name]: probeFailure(error) }));
    }
  };

  const remove = useMutation({
    mutationFn: (source: Source) => api.deleteSource(source.name),
    onSuccess: () => {
      toast.success(t('sourceDeleted'));
      setDeleteTarget(null);
      void queryClient.invalidateQueries({ queryKey: ['sources'] });
    },
    onError: () => toast.error(t('sourceDeleteFailed')),
  });

  const providerFor = (source: Source) =>
    providers.data?.find((provider) => provider.kind === source.kind);
  const resourcesAvailable = (source: Source) => {
    if (!providers.data) return undefined;
    return Boolean(providerFor(source)?.resources);
  };
  const canProbeSource = (source: Source) => Boolean(providerFor(source)?.resources?.probe);
  const columns = buildSourceColumns({
    t,
    language,
    providerFor,
    resourcesAvailable,
    canProbeSource,
    probes,
    syncPending: sync.isPending,
    onConfigure: (source) => {
      setDialogSource(source);
      setDialogOpen(true);
    },
    onProbe: (source) => {
      void test(source);
    },
    onSync: (source) => {
      sync.mutate(source);
    },
    onDelete: (source) => {
      setDeleteTarget(source);
    },
  });

  if (!can('sources.manage')) {
    return (
      <AppShell title={title}>
        <NoPermission permission="sources.manage" />
      </AppShell>
    );
  }

  return (
    <AppShell
      title={title}
      actions={
        <Button
          variant="default"
          onClick={() => {
            setDialogSource(null);
            setDialogOpen(true);
          }}
        >
          <Plus className="size-3.5" /> {t('sourcesAddAction')}
        </Button>
      }
    >
      <Panel>
        <QueryBoundary query={sources} rows={4}>
          {(items) =>
            items.length === 0 ? (
              <EmptyState title={t('sourcesEmptyTitle')} hint={t('sourcesEmptyHint')} />
            ) : (
              <DataTable
                id="sources"
                label={title}
                columns={columns}
                data={items}
                rowKey={(source) => source.name}
                rowLabel={(source) => source.name}
                {...serverColumnFilters(search, navigate)}
              />
            )
          }
        </QueryBoundary>
      </Panel>

      {dialogOpen ? (
        <SourceDialog
          key={dialogSource?.name ?? 'new'}
          open={dialogOpen}
          onOpenChange={setDialogOpen}
          source={dialogSource}
        />
      ) : null}

      <ConfirmDangerous
        open={Boolean(deleteTarget)}
        onOpenChange={(next) => {
          if (!next) setDeleteTarget(null);
        }}
        title={t('sourceDeleteTitle')}
        description={deleteTarget ? t('sourceDeleteDescription', { name: deleteTarget.name }) : ''}
        confirmWord={deleteTarget?.name ?? t('sourceDeleteConfirmWord')}
        confirmLabel={t('sourceDeleteConfirmLabel')}
        pending={remove.isPending}
        consequences={[
          t('sourceDeleteConsequence1'),
          t('sourceDeleteConsequence2'),
          t('sourceDeleteConsequence3'),
        ]}
        onConfirm={() => {
          if (deleteTarget) remove.mutate(deleteTarget);
        }}
      />
    </AppShell>
  );
}

import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { createFileRoute, Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { toast } from 'sonner';
import { Copy, Eye, EyeOff, Plus, Search, X } from 'lucide-react';
import { api, type ApiError, ApiValidationError, type TemplateListItem } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { createStarterNode } from '@/components/urm/canvas/model/editor-state';
import { ListTabs } from '@/components/urm/list-controls';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { Panel, Pill, FormActions } from '@/components/urm/primitives';
import { EmptyState, NoPermission, QueryBoundary } from '@/components/urm/states';
import { CatalogTabs } from '@/components/forms/catalog-tabs';
import { ProcessLaunchDialog } from '@/components/urm/process-launch-dialog';
import { useSession } from '@/hooks/use-session';
import { useSectionTitle } from '@/navigation';
import { formatDateTime } from '@/lib/format';
import { translate, documentLanguage, useText } from '@/i18n/messages';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';

const HIDDEN_KEY = 'urm.processes.hidden';
const DEFAULT_HIDDEN = ['access-miro', 'access-github', 'access-google-workspace'];

function readHiddenTemplates(): Set<string> {
  if (typeof window === 'undefined') return new Set(DEFAULT_HIDDEN);
  const raw = window.localStorage.getItem(HIDDEN_KEY);
  if (raw === null) return new Set(DEFAULT_HIDDEN);
  try {
    const list: unknown = JSON.parse(raw);
    return Array.isArray(list)
      ? new Set(list.filter((x): x is string => typeof x === 'string'))
      : new Set(DEFAULT_HIDDEN);
  } catch {
    return new Set(DEFAULT_HIDDEN);
  }
}

function writeHiddenTemplates(set: Set<string>): void {
  window.localStorage.setItem(HIDDEN_KEY, JSON.stringify(Array.from(set)));
}

const CATEGORIES = ['all', 'access', 'lifecycle', 'accounts', 'integrations'] as const;
const CATEGORY_CHOICES = [...CATEGORIES.slice(1), 'custom'] as const;

function categoryLabel(category: string, t: ReturnType<typeof useText>): string {
  switch (category) {
    case 'access':
      return t('processesCategoryAccess');
    case 'lifecycle':
      return t('processesCategoryLifecycle');
    case 'accounts':
      return t('processesCategoryAccounts');
    case 'integrations':
      return t('processesCategoryIntegrations');
    case 'custom':
      return t('processesCategoryCustom');
    default:
      return t('processesCategoryAll');
  }
}

/** Template names are URL path segments: a lowercase, hyphen-separated slug. */
const PROCESS_NAME_MAX_LENGTH = 80;
const PROCESS_NAME_PATTERN = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

export type ProcessNameProblem = 'format' | 'length';

/** The reason `name` is not a valid template slug, or `undefined` when it is. */
export function processNameProblem(name: string): ProcessNameProblem | undefined {
  if (name.length > PROCESS_NAME_MAX_LENGTH) return 'length';
  if (!PROCESS_NAME_PATTERN.test(name)) return 'format';
  return undefined;
}

export const Route = createFileRoute('/processes')({
  head: () => ({
    meta: [
      { title: translate('metaProcessesTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaProcessesDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaProcessesTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaProcessesOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: ProcessesRoute,
});

function ProcessesRoute() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  return pathname === '/processes' || pathname === '/processes/' ? <ProcessesPage /> : <Outlet />;
}

function buildTemplateColumns({
  t,
  section,
  hiddenNames,
  canStartRun,
  canPublish,
  editPending,
  editVariables,
  onRun,
  onCopy,
  onToggleHidden,
  onEdit,
}: Readonly<{
  t: ReturnType<typeof useText>;
  section: string;
  hiddenNames: ReadonlySet<string>;
  canStartRun: boolean;
  canPublish: boolean;
  editPending: boolean;
  editVariables: string | undefined;
  onRun: (name: string) => void;
  onCopy: (name: string) => void;
  onToggleHidden: (name: string) => void;
  onEdit: (name: string) => void;
}>): DataColumn<TemplateListItem>[] {
  return [
    {
      id: 'name',
      header: t('tableName'),
      required: true,
      getFilterValue: (template) => template.display_title,
      filter: { kind: 'text' },
      cell: (template) => (
        <Link
          to="/processes/$name"
          params={{ name: template.name }}
          className="font-medium hover:underline"
        >
          {template.display_title}
        </Link>
      ),
    },
    {
      id: 'slug',
      header: t('formFieldName'),
      defaultHidden: true,
      getFilterValue: (template) => template.name,
      filter: { kind: 'text' },
      cell: (template) => template.name,
    },
    {
      id: 'category',
      header: t('tableCategory'),
      getFilterValue: (template) => template.category || 'custom',
      filter: {
        kind: 'select',
        options: CATEGORY_CHOICES.map((value) => ({
          value,
          label: categoryLabel(value, t),
        })),
      },
      cell: (template) => categoryLabel(template.category || 'custom', t),
    },
    {
      id: 'status',
      header: t('tableStatus'),
      required: true,
      getFilterValue: (template) => (template.published ? 'published' : 'draft'),
      filter: {
        kind: 'select',
        options: [
          { value: 'published', label: t('processPublished') },
          { value: 'draft', label: t('processDraft') },
        ],
      },
      cell: (template) => (
        <Pill tone={template.published ? 'ok' : 'warn'}>
          {template.published ? t('processPublished') : t('processDraft')}
        </Pill>
      ),
    },
    {
      id: 'updated',
      header: t('attrChangedAt'),
      defaultHidden: section === 'library',
      getFilterValue: (template) => template.updated_at,
      filter: { kind: 'date' },
      cell: (template) => formatDateTime(template.updated_at),
    },
    ...(section === 'library'
      ? [
          {
            id: 'visibility',
            header: t('tableVisibility'),
            getFilterValue: (template: TemplateListItem) =>
              hiddenNames.has(template.name) ? 'hidden' : 'available',
            filter: {
              kind: 'select' as const,
              options: [
                { value: 'available', label: t('processAvailable') },
                { value: 'hidden', label: t('processHidden') },
              ],
            },
            cell: (template: TemplateListItem) =>
              hiddenNames.has(template.name) ? t('processHidden') : t('processAvailable'),
          },
        ]
      : []),
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      cell: (template) => (
        <TemplateRowActions
          template={template}
          hidden={hiddenNames.has(template.name)}
          preparing={editPending && editVariables === template.name}
          editPending={editPending}
          canStartRun={canStartRun}
          canPublish={canPublish}
          onRun={onRun}
          onCopy={onCopy}
          onToggleHidden={onToggleHidden}
          onEdit={onEdit}
          t={t}
        />
      ),
    },
  ];
}

function TemplateRowActions({
  template,
  hidden,
  preparing,
  editPending,
  canStartRun,
  canPublish,
  onRun,
  onCopy,
  onToggleHidden,
  onEdit,
  t,
}: Readonly<{
  template: TemplateListItem;
  hidden: boolean;
  preparing: boolean;
  editPending: boolean;
  canStartRun: boolean;
  canPublish: boolean;
  onRun: (name: string) => void;
  onCopy: (name: string) => void;
  onToggleHidden: (name: string) => void;
  onEdit: (name: string) => void;
  t: ReturnType<typeof useText>;
}>) {
  return (
    <div className="flex flex-wrap gap-2">
      {canStartRun ? (
        <Button
          size="sm"
          disabled={!template.published}
          onClick={() => {
            onRun(template.name);
          }}
        >
          {t('processRun')}
        </Button>
      ) : null}
      {templatePublishAction({
        template,
        hidden,
        preparing,
        editPending,
        canPublish,
        onCopy,
        onToggleHidden,
        onEdit,
        t,
      })}
    </div>
  );
}

/** System templates are copied or hidden; own templates open the editor, queuing a draft first. */
function templatePublishAction({
  template,
  hidden,
  preparing,
  editPending,
  canPublish,
  onCopy,
  onToggleHidden,
  onEdit,
  t,
}: Readonly<{
  template: TemplateListItem;
  hidden: boolean;
  preparing: boolean;
  editPending: boolean;
  canPublish: boolean;
  onCopy: (name: string) => void;
  onToggleHidden: (name: string) => void;
  onEdit: (name: string) => void;
  t: ReturnType<typeof useText>;
}>) {
  if (!canPublish) return null;
  if (template.is_system) {
    return (
      <>
        <Button
          size="sm"
          variant="outline"
          onClick={() => {
            onCopy(template.name);
          }}
        >
          <Copy className="size-3" aria-hidden="true" />
          {t('processesCopy')}
        </Button>
        <Button
          size="sm"
          variant="outline"
          onClick={() => {
            onToggleHidden(template.name);
          }}
        >
          {hidden ? (
            <Eye className="size-3" aria-hidden="true" />
          ) : (
            <EyeOff className="size-3" aria-hidden="true" />
          )}
          {hidden ? t('processesRestoreAction') : t('processesHideAction')}
        </Button>
      </>
    );
  }
  if (template.published) {
    return (
      <Button
        size="sm"
        variant="outline"
        disabled={editPending}
        aria-busy={preparing}
        onClick={() => {
          onEdit(template.name);
        }}
      >
        {t(preparing ? 'processesPreparingDraft' : 'processesEdit')}
      </Button>
    );
  }
  return (
    <Button asChild size="sm" variant="outline">
      <Link to="/processes/$name" params={{ name: template.name }}>
        {t('processesEdit')}
      </Link>
    </Button>
  );
}

function ProcessesPage() {
  const t = useText();
  const title = useSectionTitle('/processes');
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [createOpen, setCreateOpen] = useState(false);
  const [copyFrom, setCopyFrom] = useState<string | null>(null);
  const [launchName, setLaunchName] = useState<string | null>(null);
  const [launchOpen, setLaunchOpen] = useState(false);
  const [name, setName] = useState('');
  const [activeTab, setActiveTab] = useState<'active' | 'library'>('active');
  const [search, setSearch] = useState('');
  const [hiddenNames, setHiddenNames] = useState<Set<string>>(() => readHiddenTemplates());
  const [showHidden, setShowHidden] = useState(false);

  const toggleHidden = (templateName: string) => {
    setHiddenNames((prev) => {
      const next = new Set(prev);
      if (next.has(templateName)) {
        next.delete(templateName);
        toast.success(t('processesRestoreAction'));
      } else {
        next.add(templateName);
        toast.success(t('processesHideAction'));
      }
      writeHiddenTemplates(next);
      return next;
    });
  };

  const nameProblem = name === '' ? undefined : processNameProblem(name);
  let nameError: string | undefined;
  if (nameProblem === 'length')
    nameError = t('processesNameTooLong', { max: PROCESS_NAME_MAX_LENGTH });
  else if (nameProblem === 'format') nameError = t('processesNameInvalid');

  const starterBody = {
    schema_version: 1 as const,
    launch_form: {
      kind: 'inline' as const,
      schema: {
        type: 'object',
        title: t('launchFormTitle'),
        properties: {},
        required: [],
        additionalProperties: false,
      },
    },
    start: 'start',
    nodes: [createStarterNode(t('processStarterTitle'), t('processStarterNote'))],
    edges: [],
  };

  const templates = useQuery({
    queryKey: ['templates'],
    queryFn: () => api.listTemplates(),
    enabled: can('templates.publish'),
  });

  const navigate = useNavigate();
  const edit = useMutation({
    mutationFn: async (templateName: string) => {
      const current = await api.getTemplate(templateName);
      return current;
    },
    onSuccess: (draft) => {
      queryClient.setQueryData(['templates', draft.name], draft);
      void queryClient.invalidateQueries({ queryKey: ['templates'] });
      void navigate({
        to: '/processes/$name',
        params: { name: draft.name },
      });
    },
  });
  const create = useMutation({
    mutationFn: async () => {
      const body = copyFrom ? (await api.getTemplate(copyFrom)).body : starterBody;
      return api.createTemplate({ name, body });
    },
    onSuccess: (created) => {
      toast.success(t('processesCreated'));
      setCreateOpen(false);
      const createdName = created.name;
      setName('');
      void queryClient.invalidateQueries({ queryKey: ['templates'] });
      // C-3: созданный черновик открывается сразу, без лишнего клика в списке.
      void navigate({
        to: '/processes/$name',
        params: { name: createdName },
      });
    },
    onError: (error: ApiError) => {
      if (error.status === 409) {
        toast.error(t('processesNameConflict'));
      } else {
        toast.error(
          error instanceof ApiValidationError
            ? error.violations.map((v) => v.message).join('; ')
            : error.message,
        );
      }
    },
  });

  const processTable = (items: TemplateListItem[], section: string, label: string) => (
    <DataTable
      key={section}
      id={`processes.${section}`}
      label={label}
      data={items}
      rowKey={(template) => template.name}
      columns={buildTemplateColumns({
        t,
        section,
        hiddenNames,
        canStartRun: can('runs.start'),
        canPublish: can('templates.publish'),
        editPending: edit.isPending,
        editVariables: edit.variables,
        onRun: (name) => {
          setLaunchName(name);
          setLaunchOpen(true);
        },
        onCopy: (name) => {
          setCopyFrom(name);
          setName('');
          setCreateOpen(true);
        },
        onToggleHidden: (name) => {
          toggleHidden(name);
        },
        onEdit: (name) => {
          edit.mutate(name);
        },
      })}
    />
  );

  if (!can('templates.publish')) {
    return (
      <AppShell title={title}>
        <NoPermission permission="templates.publish" />
      </AppShell>
    );
  }

  return (
    <AppShell
      title={title}
      actions={
        can('templates.publish') ? (
          <Button
            variant="default"
            size="sm"
            onClick={() => {
              setCopyFrom(null);
              setName('');
              setCreateOpen(true);
            }}
          >
            <Plus className="size-3.5" /> {t('processesNewAction')}
          </Button>
        ) : null
      }
    >
      <CatalogTabs />
      {edit.isError ? (
        <p role="alert" className="text-sm text-danger mb-3">
          {t('processesEditFailed')}
        </p>
      ) : null}

      <QueryBoundary query={templates} rows={5}>
        {(items) => {
          if (items.length === 0) {
            return <EmptyState title={t('processesEmptyTitle')} hint={t('processesEmptyHint')} />;
          }

          const hiddenCount = items.filter(
            (item) => item.is_system && hiddenNames.has(item.name),
          ).length;

          const matchesFilter = (item: TemplateListItem, tab: 'active' | 'library') => {
            if (tab === 'library') {
              if (!item.is_system) return false;
            } else if (item.is_system && hiddenNames.has(item.name) && !showHidden) {
              return false;
            }

            if (search.trim()) {
              const q = search.trim().toLowerCase();
              return (
                item.name.toLowerCase().includes(q) || item.display_title.toLowerCase().includes(q)
              );
            }

            return true;
          };

          const ownFiltered = items.filter((t) => !t.is_system && matchesFilter(t, 'active'));
          const systemFiltered = items.filter((t) => t.is_system && matchesFilter(t, 'active'));
          const libraryFiltered = items.filter((t) => t.is_system && matchesFilter(t, 'library'));

          return (
            <div className="flex flex-col gap-5">
              {/* Top View Selector & Show Hidden Toggle */}
              <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border pb-2">
                <ListTabs
                  value={activeTab}
                  onChange={setActiveTab}
                  items={[
                    { value: 'active', label: t('processesTabActive') },
                    { value: 'library', label: t('processesTabLibrary') },
                  ]}
                  className="mb-0"
                />

                {activeTab === 'active' && hiddenCount > 0 ? (
                  <Button
                    type="button"
                    variant={showHidden ? 'secondary' : 'ghost'}
                    size="sm"
                    className="h-8 gap-1.5 text-xs text-muted-foreground hover:text-foreground"
                    onClick={() => {
                      setShowHidden(!showHidden);
                    }}
                  >
                    {showHidden ? <Eye className="size-3.5" /> : <EyeOff className="size-3.5" />}
                    <span>{t('processesShowHidden', { count: hiddenCount })}</span>
                  </Button>
                ) : null}
              </div>

              {/* Global search spans both collections; column facets live in the table headers. */}
              <div className="flex flex-wrap items-center justify-end gap-3">
                <div className="relative min-w-0 flex-1 max-w-xs">
                  <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
                  <Input
                    value={search}
                    onChange={(e) => {
                      setSearch(e.target.value);
                    }}
                    placeholder={t('processesSearchPlaceholder')}
                    className="h-8 pl-8 pr-7 text-xs"
                  />
                  {search ? (
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon"
                      className="absolute right-0.5 top-1/2 size-6 -translate-y-1/2 text-muted-foreground hover:text-foreground"
                      onClick={() => {
                        setSearch('');
                      }}
                    >
                      <X className="size-3" />
                    </Button>
                  ) : null}
                </div>
              </div>

              {activeTab === 'library' ? (
                <section aria-labelledby="system-library" className="space-y-3">
                  <h2 id="system-library" className="text-sm font-semibold">
                    {t('processesTabLibrary')}
                  </h2>
                  <Panel>
                    {processTable(libraryFiltered, 'library', t('processesTabLibrary'))}
                  </Panel>
                </section>
              ) : (
                <div className="space-y-6">
                  <section aria-labelledby="own-processes" className="space-y-3">
                    <h2 id="own-processes" className="text-sm font-semibold">
                      {t('processesOwnTitle')}
                    </h2>
                    <Panel>{processTable(ownFiltered, 'own', t('processesOwnTitle'))}</Panel>
                  </section>
                  <section aria-labelledby="system-processes" className="space-y-3">
                    <h2 id="system-processes" className="text-sm font-semibold">
                      {t('processesSystemTitle')}
                    </h2>
                    <Panel>
                      {processTable(systemFiltered, 'system', t('processesSystemTitle'))}
                    </Panel>
                  </section>
                </div>
              )}
            </div>
          );
        }}
      </QueryBoundary>
      {launchName ? (
        <ProcessLaunchDialog
          name={launchName}
          intent={{ kind: 'run' }}
          open={launchOpen}
          onOpenChange={setLaunchOpen}
        />
      ) : null}

      <Dialog open={createOpen} onOpenChange={setCreateOpen}>
        <DialogContent className="max-w-md">
          <DialogHeader>
            <DialogTitle className="text-foreground">
              {t(copyFrom ? 'processesCopyTitle' : 'processesNewTitle')}
            </DialogTitle>
            <DialogDescription className="text-muted-foreground">
              {t(copyFrom ? 'processesCopyDescription' : 'processesNewDescription')}
            </DialogDescription>
          </DialogHeader>
          <label className="block">
            <span className="text-xs font-medium text-muted-foreground">
              {t('processesNameLabel')}
            </span>
            <Input
              value={name}
              onChange={(e) => {
                setName(e.target.value);
              }}
              placeholder="contractor-access"
              aria-invalid={nameError !== undefined}
              aria-describedby={nameError === undefined ? undefined : 'process-name-error'}
              className="mt-1 w-full font-mono text-sm"
            />
            {nameError ? (
              <p id="process-name-error" role="alert" className="mt-1 text-xs text-danger">
                {nameError}
              </p>
            ) : null}
          </label>
          <FormActions
            onCancel={() => {
              setCreateOpen(false);
            }}
            onSubmit={() => {
              if (nameError !== undefined) return;
              create.mutate();
            }}
            submitLabel={t('processesCreateDraft')}
            disabled={!name || nameError !== undefined || create.isPending}
          />
        </DialogContent>
      </Dialog>
    </AppShell>
  );
}

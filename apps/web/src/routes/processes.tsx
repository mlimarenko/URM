import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { createFileRoute, Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { toast } from 'sonner';
import { Copy, Eye, EyeOff, Pencil, Play, Plus, Search, X } from 'lucide-react';
import { api, type ApiError, ApiValidationError, type TemplateListItem } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { createStarterNode } from '@/components/urm/canvas/model/editor-state';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { RowActionBar, type RowInlineAction } from '@/components/urm/row-actions';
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

function readHiddenTemplates(): Set<string> {
  if (typeof window === 'undefined') return new Set();
  const raw = window.localStorage.getItem(HIDDEN_KEY);
  if (raw === null) return new Set();
  try {
    const list: unknown = JSON.parse(raw);
    return Array.isArray(list)
      ? new Set(list.filter((x): x is string => typeof x === 'string'))
      : new Set();
  } catch {
    return new Set();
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
      cell: (template) =>
        canPublish ? (
          <Link
            to="/processes/$name"
            params={{ name: template.name }}
            className="font-medium hover:underline"
          >
            {template.display_title}
          </Link>
        ) : (
          <Button
            type="button"
            variant="link"
            className="h-auto whitespace-normal p-0 text-left"
            onClick={() => {
              onRun(template.name);
            }}
          >
            {template.display_title}
          </Button>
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
        <Pill tone={template.published ? 'ok' : 'warn'} className="whitespace-nowrap">
          {template.published ? t('processPublished') : t('processDraft')}
        </Pill>
      ),
    },
    {
      id: 'updated',
      header: t('attrChangedAt'),
      getFilterValue: (template) => template.updated_at,
      filter: { kind: 'date' },
      cell: (template) => formatDateTime(template.updated_at),
    },
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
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
  const inline: RowInlineAction[] = [];

  if (canStartRun) {
    inline.push({
      id: 'run',
      label: t('processRun'),
      icon: <Play className="size-4" aria-hidden="true" />,
      tone: 'primary',
      disabled: !template.published,
      onSelect: () => {
        onRun(template.name);
      },
    });
  }

  if (canPublish) {
    if (template.is_system) {
      inline.push(
        {
          id: 'copy',
          label: t('processesCopy'),
          icon: <Copy className="size-4" aria-hidden="true" />,
          onSelect: () => {
            onCopy(template.name);
          },
        },
        {
          id: 'visibility',
          label: hidden ? t('processesRestoreAction') : t('processesHideAction'),
          icon: hidden ? (
            <Eye className="size-4" aria-hidden="true" />
          ) : (
            <EyeOff className="size-4" aria-hidden="true" />
          ),
          onSelect: () => {
            onToggleHidden(template.name);
          },
        },
      );
    } else if (template.published) {
      inline.push({
        id: 'edit',
        label: t(preparing ? 'processesPreparingDraft' : 'processesEdit'),
        icon: <Pencil className="size-4" aria-hidden="true" />,
        disabled: editPending,
        busy: preparing,
        onSelect: () => {
          onEdit(template.name);
        },
      });
    } else {
      inline.push({
        id: 'edit',
        label: t('processesEdit'),
        icon: <Pencil className="size-4" aria-hidden="true" />,
        link: <Link to="/processes/$name" params={{ name: template.name }} />,
      });
    }
  }

  return (
    <RowActionBar
      menuLabel={t('entityActions', { name: template.display_title })}
      inline={inline}
    />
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

  const canPublish = can('templates.publish');
  const canStart = can('runs.start');
  const templates = useQuery({
    queryKey: canPublish ? ['templates'] : ['templates', { published_only: true }],
    queryFn: () => (canPublish ? api.listTemplates() : api.listTemplates({ published_only: true })),
    enabled: canPublish || canStart,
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

  if (!canPublish && !canStart) {
    return (
      <AppShell title={title}>
        <NoPermission permission="runs.start" />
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
      {canPublish && <CatalogTabs />}
      {edit.isError ? (
        <p role="alert" className="text-sm text-danger mb-3">
          {t('processesEditFailed')}
        </p>
      ) : null}

      <QueryBoundary query={templates} rows={5}>
        {(catalog) => {
          const items = canPublish
            ? catalog
            : catalog.filter((item) => item.published && !item.resource_context);
          if (items.length === 0) {
            return <EmptyState title={t('processesEmptyTitle')} hint={t('processesEmptyHint')} />;
          }

          const hiddenCount = items.filter(
            (item) => canPublish && item.is_system && hiddenNames.has(item.name),
          ).length;

          const query = search.trim().toLowerCase();
          const filtered = items
            .filter((item) => {
              if (canPublish && item.is_system && hiddenNames.has(item.name) && !showHidden)
                return false;
              if (!query) return true;
              return (
                item.name.toLowerCase().includes(query) ||
                item.display_title.toLowerCase().includes(query)
              );
            })
            .sort((left, right) => Number(left.is_system) - Number(right.is_system));

          return (
            <Panel>
              <DataTable
                id="processes"
                label={title}
                data={filtered}
                rowKey={(template) => template.name}
                rowLabel={(template) => template.display_title || template.name}
                selection={
                  canPublish
                    ? {
                        scope: JSON.stringify([search, showHidden]),
                        eligible: (template) => template.is_system,
                        label: (template) => t('resourceSelect', { name: template.display_title }),
                        actions: (selected, clear) => (
                          <>
                            {[false, true].map((restore) => (
                              <Button
                                key={String(restore)}
                                type="button"
                                variant="secondary"
                                size="sm"
                                disabled={
                                  !selected.some((item) => hiddenNames.has(item.name) === restore)
                                }
                                onClick={() => {
                                  setHiddenNames((previous) => {
                                    const next = new Set(previous);
                                    for (const item of selected) {
                                      if (restore) next.delete(item.name);
                                      else next.add(item.name);
                                    }
                                    writeHiddenTemplates(next);
                                    return next;
                                  });
                                  clear();
                                  toast.success(
                                    t(restore ? 'processesRestoreAction' : 'processesHideAction'),
                                  );
                                }}
                              >
                                {t(restore ? 'processesRestoreAction' : 'processesHideAction')}
                              </Button>
                            ))}
                          </>
                        ),
                      }
                    : undefined
                }
                columns={buildTemplateColumns({
                  t,
                  hiddenNames,
                  canStartRun: can('runs.start'),
                  canPublish: can('templates.publish'),
                  editPending: edit.isPending,
                  editVariables: edit.variables,
                  onRun: (templateName) => {
                    setLaunchName(templateName);
                    setLaunchOpen(true);
                  },
                  onCopy: (templateName) => {
                    setCopyFrom(templateName);
                    setName('');
                    setCreateOpen(true);
                  },
                  onToggleHidden: (templateName) => {
                    toggleHidden(templateName);
                  },
                  onEdit: (templateName) => {
                    edit.mutate(templateName);
                  },
                })}
                toolbar={
                  <>
                    <div className="relative w-full min-w-0 sm:w-72">
                      <Search
                        className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
                        aria-hidden="true"
                      />
                      <Input
                        value={search}
                        onChange={(e) => {
                          setSearch(e.target.value);
                        }}
                        placeholder={t('processesSearchPlaceholder')}
                        aria-label={t('processesSearchPlaceholder')}
                        className="h-9 pl-9 pr-8"
                      />
                      {search ? (
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          aria-label={t('clearSearch')}
                          className="absolute right-1 top-1/2 size-7 -translate-y-1/2 text-muted-foreground hover:text-foreground"
                          onClick={() => {
                            setSearch('');
                          }}
                        >
                          <X className="size-3.5" aria-hidden="true" />
                        </Button>
                      ) : null}
                    </div>
                    {hiddenCount > 0 ? (
                      <Button
                        type="button"
                        variant={showHidden ? 'secondary' : 'ghost'}
                        size="sm"
                        className="gap-1.5 text-xs text-muted-foreground hover:text-foreground"
                        onClick={() => {
                          setShowHidden(!showHidden);
                        }}
                      >
                        {showHidden ? (
                          <Eye className="size-3.5" aria-hidden="true" />
                        ) : (
                          <EyeOff className="size-3.5" aria-hidden="true" />
                        )}
                        <span>{t('processesShowHidden', { count: hiddenCount })}</span>
                      </Button>
                    ) : null}
                  </>
                }
              />
            </Panel>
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

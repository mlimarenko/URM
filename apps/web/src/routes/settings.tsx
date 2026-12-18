import { createFileRoute } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query';
import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { toast } from 'sonner';
import { Plus, Save, Trash2 } from 'lucide-react';
import { api, type ApiError, type GroupRoleMapping, type VersionInfo } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { ApiTokensSettings } from '@/components/urm/api-tokens-settings';
import { BrandingSettings } from '@/components/urm/branding-settings';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { PanelHeader } from '@/components/urm/primitives';
import { RetentionSettings } from '@/components/urm/retention-settings';
import { RolesSettings } from '@/components/urm/roles-settings';
import { TelemetrySettings } from '@/components/urm/telemetry-settings';
import { InlineError, QueryBoundary } from '@/components/urm/states';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { useSession } from '@/hooks/use-session';
import { useSectionTitle } from '@/navigation';
import { useLanguage, type Language } from '@/i18n/context';
import { documentLanguage, translate, translateIssue, useText } from '@/i18n/messages';
import { roleLabel } from '@/lib/vocabulary';
import { formatDateTime } from '@/lib/format';

interface DraftMapping extends GroupRoleMapping {
  rowId: string;
}

type SettingsTab = 'personal' | 'access' | 'tokens' | 'retention' | 'appearance' | 'install';

const withRowIds = (items: readonly GroupRoleMapping[]): DraftMapping[] =>
  items.map((item) => ({ ...item, rowId: item.group_name }));

const withoutRowAt = (items: readonly DraftMapping[], index: number): DraftMapping[] =>
  items.filter((_, position) => position !== index);

export const Route = createFileRoute('/settings')({
  head: () => ({
    meta: [
      { title: translate('metaSettingsTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaSettingsDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaSettingsTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaSettingsOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: SettingsPage,
});

interface MappingIssue {
  path: readonly PropertyKey[];
  message: string;
}

function MappingErrorMessages({
  id,
  issues,
  language,
  announce,
}: Readonly<{
  id: string;
  issues: readonly MappingIssue[];
  language: Language;
  announce?: boolean;
}>) {
  if (!issues.length) return null;
  return (
    <InlineError id={id} announce={announce ?? false} className="mt-1 text-xs">
      {issues.map((issue) => (
        <span key={issue.message} className="block">
          {translateIssue(issue.message, language)}
        </span>
      ))}
    </InlineError>
  );
}

function settingsTabs(
  t: ReturnType<typeof useText>,
  canManage: boolean,
  canCleanup: boolean,
): { id: SettingsTab; label: string }[] {
  const tabs: { id: SettingsTab; label: string }[] = [
    { id: 'personal', label: t('settingsPersonalTab') },
  ];
  if (!canManage) return tabs;
  tabs.push(
    { id: 'access', label: t('settingsAccessTab') },
    { id: 'tokens', label: t('apiTokensTitle') },
  );
  if (canCleanup) tabs.push({ id: 'retention', label: t('retentionTitle') });
  tabs.push(
    { id: 'appearance', label: t('brandingTitle') },
    { id: 'install', label: t('settingsInstallTitle') },
  );
  return tabs;
}

function buildGroupRoleColumns({
  t,
  language,
  draft,
  roleNames,
  attempted,
  issues,
  onUpdate,
  onRemove,
}: Readonly<{
  t: ReturnType<typeof useText>;
  language: Language;
  draft: readonly DraftMapping[];
  roleNames: readonly string[];
  attempted: boolean;
  issues: readonly MappingIssue[];
  onUpdate: (index: number, patch: Partial<GroupRoleMapping>) => void;
  onRemove: (index: number) => void;
}>): DataColumn<DraftMapping>[] {
  const issuesForField = (index: number, field: keyof GroupRoleMapping) =>
    attempted ? issues.filter((issue) => issue.path[0] === index && issue.path[1] === field) : [];
  return [
    {
      id: 'group',
      header: t('settingsGroupColumn'),
      className: 'min-w-32 sm:min-w-36',
      cell: (mapping) => {
        const index = draft.indexOf(mapping);
        const fieldIssues = issuesForField(index, 'group_name');
        const errorId = `sso-group-errors-${String(index)}`;
        return (
          <div>
            <Input
              aria-label={t('settingsGroupRowAria', { row: String(index + 1) })}
              aria-describedby={fieldIssues.length ? `sso-group-hint ${errorId}` : 'sso-group-hint'}
              value={mapping.group_name}
              maxLength={255}
              onChange={(e) => {
                onUpdate(index, { group_name: e.target.value });
              }}
              aria-invalid={fieldIssues.length > 0}
              placeholder={t('settingsGroupPlaceholder')}
              className="min-w-0 font-mono text-sm"
            />
            <MappingErrorMessages id={errorId} issues={fieldIssues} language={language} />
          </div>
        );
      },
    },
    {
      id: 'role',
      header: t('settingsRoleColumn'),
      required: true,
      cell: (mapping) => {
        const index = draft.indexOf(mapping);
        const fieldIssues = issuesForField(index, 'role');
        const errorId = `sso-role-errors-${String(index)}`;
        return (
          <div>
            <Select
              value={mapping.role}
              onValueChange={(role) => {
                onUpdate(index, { role });
              }}
            >
              <SelectTrigger
                aria-label={t('settingsRoleRowAria', { row: String(index + 1) })}
                aria-invalid={fieldIssues.length > 0}
                aria-describedby={fieldIssues.length ? errorId : undefined}
                className="min-w-0 aria-invalid:border-danger max-sm:px-2 max-sm:text-xs"
              >
                <SelectValue placeholder={t('settingsRolePlaceholder')} />
              </SelectTrigger>
              <SelectContent>
                {roleNames.map((role) => (
                  <SelectItem key={role} value={role}>
                    {roleLabel(role, language)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <MappingErrorMessages id={errorId} issues={fieldIssues} language={language} />
          </div>
        );
      },
    },
    {
      id: 'actions',
      header: t('settingsActions'),
      required: true,
      className: 'w-16 min-w-0',
      cell: (mapping) => {
        const index = draft.indexOf(mapping);
        return (
          <Button
            variant="ghost"
            size="icon"
            className="size-8 text-muted-foreground hover:text-danger"
            onClick={() => {
              onRemove(index);
            }}
            aria-label={t('settingsDeleteGroupAria', {
              name: mapping.group_name || String(index + 1),
            })}
            title={t('settingsDeleteRow')}
          >
            <Trash2 />
          </Button>
        );
      },
    },
  ];
}

function GroupRoleSettings({
  t,
  language,
  columns,
  draft,
  mappings,
  attempted,
  issues,
  dirty,
  saving,
  rolesPending,
  rolesReady,
  onAdd,
  onSave,
}: Readonly<{
  t: ReturnType<typeof useText>;
  language: Language;
  columns: DataColumn<DraftMapping>[];
  draft: readonly DraftMapping[];
  mappings: UseQueryResult<GroupRoleMapping[]>;
  attempted: boolean;
  issues: readonly MappingIssue[];
  dirty: boolean;
  saving: boolean;
  rolesPending: boolean;
  rolesReady: boolean;
  onAdd: () => void;
  onSave: () => boolean;
}>) {
  const section = useRef<HTMLElement>(null);
  const [focusRequest, setFocusRequest] = useState(0);
  const mappingIssues = attempted ? issues.filter((issue) => issue.path.length === 0) : [];
  useLayoutEffect(() => {
    if (!focusRequest) return;
    const invalidField = section.current?.querySelector<HTMLElement>('[aria-invalid="true"]');
    const summary = section.current?.querySelector<HTMLElement>('[data-mapping-errors]');
    (invalidField ?? summary)?.focus();
  }, [focusRequest]);

  return (
    <div className="flex flex-col gap-6">
      <section ref={section} aria-labelledby="sso-heading">
        <PanelHeader
          title={t('settingsSsoTitle')}
          titleId="sso-heading"
          actions={
            <>
              <Button
                variant="ghost"
                size="sm"
                disabled={rolesPending || !rolesReady}
                onClick={onAdd}
              >
                <Plus /> {t('settingsAdd')}
              </Button>
              <Button
                size="sm"
                onClick={() => {
                  if (!onSave()) setFocusRequest((request) => request + 1);
                }}
                disabled={!dirty || saving || rolesPending}
              >
                <Save /> {t('settingsSave')}
              </Button>
            </>
          }
        />
        <p id="sso-group-hint" className="mb-3 text-sm text-muted-foreground">
          {t('settingsGroupHint')}
        </p>
        <QueryBoundary query={mappings} rows={4}>
          {() => (
            <DataTable
              id="settings-group-roles"
              label={t('settingsSsoTitle')}
              data={draft}
              rowKey={(mapping) => mapping.rowId}
              pagination={false}
              columns={columns}
            />
          )}
        </QueryBoundary>
        {mappingIssues.length ? (
          <div data-mapping-errors tabIndex={-1}>
            <MappingErrorMessages
              id="sso-mapping-errors"
              issues={mappingIssues}
              language={language}
              announce
            />
          </div>
        ) : null}
      </section>

      <RolesSettings />
    </div>
  );
}

function VersionDetails({
  version,
  t,
}: Readonly<{ version: VersionInfo | undefined; t: ReturnType<typeof useText> }>) {
  if (!version)
    return <p className="text-sm text-muted-foreground">{t('settingsVersionUnknown')}</p>;
  const rows: [string, string][] = [
    [t('settingsService'), version.name],
    [t('settingsVersion'), version.version],
    [t('settingsRevision'), version.revision ?? t('unknown')],
    [t('settingsBuild'), version.built_at ? formatDateTime(version.built_at) : t('unknown')],
  ];
  return (
    <section aria-label={t('settingsInstallTitle')}>
      <dl className="grid grid-cols-2 gap-4 text-sm sm:grid-cols-4">
        {rows.map(([label, value]) => (
          <div key={label} className="min-w-0">
            <dt className="mb-1 text-xs text-muted-foreground">{label}</dt>
            <dd className="break-all font-mono text-foreground">{value}</dd>
          </div>
        ))}
      </dl>
    </section>
  );
}

function SettingsPage() {
  const title = useSectionTitle('/settings');
  const { language } = useLanguage();
  const t = useText();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [tab, setTab] = useState<SettingsTab>(can('settings.manage') ? 'access' : 'personal');
  const [changes, setChanges] = useState<DraftMapping[] | null>(null);
  const nextRowId = useRef(0);
  const [attempted, setAttempted] = useState(false);

  const mappings = useQuery({
    queryKey: ['settings', 'group-role-mappings'],
    queryFn: api.getGroupRoleMappings,
    enabled: can('settings.manage'),
  });

  const roles = useQuery({
    queryKey: ['settings', 'roles'],
    queryFn: api.listRoles,
    enabled: can('settings.manage'),
  });

  const version = useQuery({ queryKey: ['version'], queryFn: api.getVersion });

  const draft = changes ?? withRowIds(mappings.data ?? []);
  const dirty = changes !== null;

  const save = useMutation({
    mutationFn: () =>
      api.putGroupRoleMappings(draft.map(({ group_name, role }) => ({ group_name, role }))),
    onSuccess: (saved) => {
      toast.success(t('settingsSaved'));
      queryClient.setQueryData(['settings', 'group-role-mappings'], saved);
      setChanges(null);
      setAttempted(false);
      void queryClient.invalidateQueries({ queryKey: ['settings'] });
      void queryClient.invalidateQueries({ queryKey: ['auth', 'me'] });
    },
    onError: (error: ApiError) =>
      toast.error(error.status === 409 ? t('settingsAdminRequired') : t('settingsSaveFailed')),
  });

  const update = (index: number, patch: Partial<GroupRoleMapping>) => {
    setChanges((prev) =>
      (prev ?? withRowIds(mappings.data ?? [])).map((item, i) =>
        i === index ? { ...item, ...patch } : item,
      ),
    );
  };

  const validation = api.groupRoleMappingsSchema.safeParse(draft);
  const issues = validation.success ? [] : validation.error.issues;
  const saveChanges = () => {
    setAttempted(true);
    if (!validation.success) return false;
    if (roles.isError || !roles.data) {
      toast.error(t('settingsSaveFailed'));
      return false;
    }
    if (!draft.every((mapping) => roles.data.some((role) => role.name === mapping.role))) {
      toast.error(t('settingsSaveFailed'));
      return false;
    }
    save.mutate();
    return true;
  };

  const canManage = can('settings.manage');
  const canCleanup = can('runs.data.cleanup');
  const tabs = settingsTabs(t, canManage, canCleanup);
  // Permissions can change while a protected tab is open: the visible panel
  // follows the current session, not the stale selection.
  const activeTab: SettingsTab = tabs.some((item) => item.id === tab) ? tab : 'personal';
  const roleNames = (roles.data ?? []).map((role) => role.name);
  const columns = buildGroupRoleColumns({
    t,
    language,
    draft,
    roleNames,
    attempted,
    issues,
    onUpdate: (index, patch) => {
      update(index, patch);
    },
    onRemove: (index) => {
      setChanges((prev) => withoutRowAt(prev ?? draft, index));
    },
  });

  let panel: ReactNode;
  if (activeTab === 'personal') {
    panel = <TelemetrySettings />;
  } else if (activeTab === 'access') {
    panel = (
      <GroupRoleSettings
        t={t}
        language={language}
        columns={columns}
        draft={draft}
        mappings={mappings}
        attempted={attempted}
        issues={issues}
        dirty={dirty}
        saving={save.isPending}
        rolesPending={roles.isPending}
        rolesReady={roleNames.length > 0}
        onAdd={() => {
          nextRowId.current += 1;
          const rowId = `new-${String(nextRowId.current)}`;
          setChanges((prev) => [
            ...(prev ?? withRowIds(mappings.data ?? [])),
            { rowId, group_name: '', role: roleNames[0] ?? '' },
          ]);
        }}
        onSave={saveChanges}
      />
    );
  } else if (activeTab === 'tokens') {
    panel = <ApiTokensSettings />;
  } else if (activeTab === 'retention') {
    panel = <RetentionSettings />;
  } else if (activeTab === 'appearance') {
    panel = <BrandingSettings />;
  } else {
    panel = <VersionDetails version={version.data} t={t} />;
  }

  return (
    <AppShell title={title}>
      <div className="flex max-w-4xl flex-col gap-4">
        <div
          role="tablist"
          aria-label={t('settingsTabs')}
          className="flex flex-wrap gap-x-5 border-b border-border"
          onKeyDown={(event) => {
            const visible = tabs;
            const index = visible.findIndex((item) => item.id === activeTab);
            let next: number | undefined;
            if (event.key === 'ArrowRight') next = (index + 1) % visible.length;
            else if (event.key === 'ArrowLeft')
              next = (index - 1 + visible.length) % visible.length;
            else if (event.key === 'Home') next = 0;
            else if (event.key === 'End') next = visible.length - 1;
            if (next === undefined) return;
            event.preventDefault();
            const target = visible[next];
            if (!target) return;
            setTab(target.id);
            document.getElementById(`settings-tab-${target.id}`)?.focus();
          }}
        >
          {tabs.map((item) => {
            const active = activeTab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                role="tab"
                id={`settings-tab-${item.id}`}
                aria-selected={active}
                aria-controls={`settings-panel-${item.id}`}
                tabIndex={active ? 0 : -1}
                className={`-mb-px border-b-2 py-2 text-sm transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring max-sm:min-h-11 ${
                  active
                    ? 'border-primary font-medium text-foreground'
                    : 'border-transparent text-muted-foreground hover:text-foreground'
                }`}
                onClick={() => {
                  setTab(item.id);
                }}
              >
                {item.label}
              </button>
            );
          })}
        </div>

        <div
          role="tabpanel"
          id={`settings-panel-${activeTab}`}
          aria-labelledby={`settings-tab-${activeTab}`}
          className="pt-2"
        >
          {panel}
        </div>
      </div>
    </AppShell>
  );
}

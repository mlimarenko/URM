import { useId, useState } from 'react';
import { createSaveStore, useSaveFeedback } from './use-save-feedback';
import { useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { Eye, Pencil, Plus, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { ApiError, api, type RoleDefinition } from '@/api';
import { useSession } from '@/hooks/use-session';
import { useLanguage } from '@/i18n/context';
import { useText, type MessageKey } from '@/i18n/messages';
import { permissionGroupLabel, roleLabel } from '@/lib/vocabulary';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { DataTable, type DataColumn } from './data-table';
import { RowActionBar, type RowInlineAction } from './row-actions';
import { PermissionCheckbox } from './permission-checkbox';
import { QueryBoundary } from './states';

const BUILTIN_ORDER = ['urm-admin', 'urm-operator', 'urm-readonly'];
const PERMISSION_GROUP_ORDER = [
  'people',
  'access',
  'sources',
  'secrets',
  'templates',
  'runs',
  'schedules',
  'audit',
  'notifications',
  'mail',
  'settings',
];
const ROLE_NAME_PATTERN = /^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$/;

type Editor = { mode: 'create' } | { mode: 'edit' | 'view'; role: RoleDefinition };

type RoleDraft = {
  name: string;
  permissions: string[];
  permissionsRemoved?: boolean;
};

const roleSaves = createSaveStore<RoleDraft>();
const rolesKey = ['settings', 'roles'] as const;
type RoleEdit = { role: RoleDefinition; store: typeof roleSaves };
const editStores = new WeakMap<QueryClient, Map<string, RoleEdit>>();

function retireEdits(client: QueryClient, matches: (role: RoleDefinition) => boolean) {
  const stores = editStores.get(client);
  if (!stores) return;
  for (const [key, { role, store }] of stores) {
    if (!matches(role)) continue;
    stores.delete(key);
    // Close only subscribers of this incarnation and invalidate its pending submission.
    store.publish(client, key, null);
  }
}

function editStore(client: QueryClient, key: string, role: RoleDefinition) {
  let stores = editStores.get(client);
  if (!stores) {
    stores = new Map<string, RoleEdit>();
    editStores.set(client, stores);
    // Observe every successful list write, even between renders or while settings is closed.
    const cache = client.getQueryCache();
    cache.subscribe((event) => {
      if (event.type !== 'updated' || event.action.type !== 'success') return;
      if (event.query !== cache.find({ queryKey: rolesKey, exact: true })) return;
      const rows = client.getQueryData<RoleDefinition[]>(rolesKey);
      if (rows) retireEdits(client, (previous) => !rows.includes(previous));
    });
  }
  const current = stores.get(key);
  if (current?.role === role) return current.store;
  if (current) retireEdits(client, (previous) => previous === current.role);
  const store = createSaveStore<RoleDraft>();
  stores.set(key, { role, store });
  return store;
}

function roleName(role: RoleDefinition, language: Parameters<typeof roleLabel>[1]): string {
  return role.builtin ? roleLabel(role.name, language) : role.name;
}

function sortRoles(left: RoleDefinition, right: RoleDefinition): number {
  const leftOrder = BUILTIN_ORDER.indexOf(left.name);
  const rightOrder = BUILTIN_ORDER.indexOf(right.name);
  if (leftOrder !== -1 || rightOrder !== -1) {
    if (leftOrder === -1) return 1;
    if (rightOrder === -1) return -1;
    return leftOrder - rightOrder;
  }
  return left.name.localeCompare(right.name);
}

function groupPermissions(permissions: readonly string[]): [string, string[]][] {
  const groups = new Map<string, string[]>();
  for (const permission of [...new Set(permissions)].sort((left, right) =>
    left.localeCompare(right),
  )) {
    const group = permission.split('.')[0] ?? 'other';
    const items = groups.get(group) ?? [];
    items.push(permission);
    groups.set(group, items);
  }
  return [...groups.entries()].sort(([left], [right]) => {
    const leftOrder = PERMISSION_GROUP_ORDER.indexOf(left);
    const rightOrder = PERMISSION_GROUP_ORDER.indexOf(right);
    return (
      (leftOrder === -1 ? PERMISSION_GROUP_ORDER.length : leftOrder) -
      (rightOrder === -1 ? PERMISSION_GROUP_ORDER.length : rightOrder)
    );
  });
}

/** Permissions offered in the editor: own scopes for view, own plus actor grants for edit. */
function editorPermissions(editor: Editor | null, actorPermissions: readonly string[]): string[] {
  if (!editor) return [];
  if (editor.mode === 'create') return [...actorPermissions];
  if (editor.mode === 'edit')
    return [...new Set([...actorPermissions, ...editor.role.permissions])];
  return [...editor.role.permissions];
}

function editorDescriptionKey(mode: 'create' | 'edit' | 'view'): MessageKey {
  switch (mode) {
    case 'create':
      return 'settingsRoleCreateDescription';
    case 'edit':
      return 'settingsRoleEditDescription';
    default:
      return 'settingsRoleViewDescription';
  }
}

type Text = ReturnType<typeof useText>;
type Language = ReturnType<typeof useLanguage>['language'];

function roleColumns(
  t: Text,
  language: Language,
  roles: readonly RoleDefinition[],
  currentRole: string | undefined,
  onEdit: (editor: Editor) => void,
  onDelete: (role: RoleDefinition) => void,
): DataColumn<RoleDefinition>[] {
  return [
    {
      id: 'role',
      header: t('settingsRoleColumn'),
      className: 'min-w-36',
      getFilterValue: (role) => role.name,
      filter: {
        kind: 'select',
        options: roles.map((role) => ({ value: role.name, label: roleName(role, language) })),
      },
      cell: (role) => (
        <div className="flex min-w-0 flex-col gap-1">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-medium text-foreground">{roleName(role, language)}</span>
            <span className="rounded border border-border px-1.5 py-0.5 text-xs text-muted-foreground">
              {t(role.builtin ? 'settingsRoleBuiltin' : 'settingsRoleCustom')}
            </span>
            {currentRole === role.name ? (
              <span className="text-xs text-primary">{t('settingsCurrent')}</span>
            ) : null}
          </div>
          {role.builtin ? (
            <code className="font-mono text-xs text-muted-foreground">{role.name}</code>
          ) : null}
        </div>
      ),
    },
    {
      id: 'permissions',
      header: t('settingsRoleScopes'),
      getFilterValue: (role) => role.permissions.length,
      filter: { kind: 'number' },
      cell: (role) => t('settingsRolePermissionCount', { count: String(role.permissions.length) }),
    },
    {
      id: 'actions',
      header: t('settingsActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (role) => {
        const label = roleName(role, language);
        const inline: RowInlineAction[] = [
          {
            id: 'edit',
            label: role.builtin ? t('settingsRoleView') : t('settingsRoleEdit'),
            ariaLabel: role.builtin
              ? t('settingsRoleViewAria', { name: label })
              : t('settingsRoleEditAria', { name: label }),
            icon: role.builtin ? (
              <Eye className="size-4" aria-hidden="true" />
            ) : (
              <Pencil className="size-4" aria-hidden="true" />
            ),
            onSelect: () => {
              onEdit({ mode: role.builtin ? 'view' : 'edit', role });
            },
          },
        ];
        if (!role.builtin) {
          inline.push({
            id: 'delete',
            label: t('delete'),
            ariaLabel: t('settingsRoleDeleteAria', { name: label }),
            icon: <Trash2 className="size-4" aria-hidden="true" />,
            destructive: true,
            onSelect: () => {
              onDelete(role);
            },
          });
        }
        return <RowActionBar menuLabel={t('entityActions', { name: label })} inline={inline} />;
      },
    },
  ];
}

export function RolesSettings() {
  const t = useText();
  const { language } = useLanguage();
  const { me } = useSession();
  const queryClient = useQueryClient();
  const [editor, setEditor] = useState<(Editor & { store: typeof roleSaves; key: string }) | null>(
    null,
  );
  const [deleting, setDeleting] = useState<RoleDefinition | null>(null);

  const keyFor = (item: Editor) =>
    JSON.stringify([me?.subject, item.mode, item.mode === 'create' ? null : item.role.name]);
  if (editor && editor.key !== keyFor(editor)) setEditor(null);

  const openEditor = (next: Editor) => {
    const key = keyFor(next);
    if (
      next.mode === 'edit' &&
      !queryClient.getQueryData<RoleDefinition[]>(rolesKey)?.includes(next.role)
    )
      return;
    const store = next.mode === 'edit' ? editStore(queryClient, key, next.role) : roleSaves;
    setEditor({ ...next, store, key });
  };

  const retireRole = (name: string) => {
    retireEdits(queryClient, (role) => role.name === name);
  };

  const roles = useQuery({
    queryKey: rolesKey,
    queryFn: api.listRoles,
    // RoleDefinition has no stable ID. Equal JSON must not revive an old row reference.
    structuralSharing: false,
  });

  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: ['settings', 'roles'] });
    void queryClient.invalidateQueries({ queryKey: ['auth', 'me'] });
  };

  const remove = useMutation({
    mutationFn: (name: string) => api.deleteRole(name),
    onSuccess: (_, name) => {
      retireRole(name);
      toast.success(t('settingsRoleDeleted'));
      setDeleting(null);
      refresh();
    },
    onError: (error: unknown) => {
      toast.error(
        error instanceof ApiError && error.status === 409
          ? t('settingsRoleDeleteInUse')
          : t('settingsRoleDeleteFailed'),
      );
    },
  });

  const actorPermissions = me?.permissions ?? [];
  const permissionsForEditor = editorPermissions(editor, actorPermissions);

  return (
    <section aria-labelledby="roles-heading" className="flex flex-col gap-3">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h2 id="roles-heading" className="text-sm font-semibold text-foreground">
            {t('settingsRolesRightsTitle')}
          </h2>
          <p className="mt-1 max-w-2xl text-sm text-muted-foreground">
            {t('settingsRolesDescription')}
          </p>
        </div>
        <Button
          size="sm"
          onClick={() => {
            openEditor({ mode: 'create' });
          }}
        >
          <Plus /> {t('settingsRoleCreate')}
        </Button>
      </div>

      <QueryBoundary query={roles} rows={3}>
        {(items) => {
          const sortedRoles = [...items].sort(sortRoles);
          return (
            <DataTable
              id="settings-roles"
              label={t('settingsRolesRightsTitle')}
              data={sortedRoles}
              rowKey={(role) => role.name}
              rowLabel={(role) => roleName(role, language)}
              columns={roleColumns(
                t,
                language,
                sortedRoles,
                me?.role ?? undefined,
                openEditor,
                setDeleting,
              )}
            />
          );
        }}
      </QueryBoundary>

      <p className="text-xs text-muted-foreground">{t('settingsRolesSystemHint')}</p>

      {editor ? (
        <RoleEditorDialog
          key={editor.key}
          editorKey={editor.key}
          store={editor.store}
          onCreated={retireRole}
          mode={editor.mode}
          role={editor.mode === 'create' ? null : editor.role}
          permissions={permissionsForEditor}
          onClose={() => {
            setEditor((current) => (current === editor ? null : current));
          }}
          onSaved={refresh}
        />
      ) : null}

      {deleting ? (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setDeleting(null);
          }}
        >
          <DialogContent className="sm:max-w-md">
            <DialogHeader>
              <DialogTitle>{t('settingsRoleDeleteTitle')}</DialogTitle>
              <DialogDescription>
                {t('settingsRoleDeleteDescription', { name: roleName(deleting, language) })}
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button
                variant="outline"
                onClick={() => {
                  setDeleting(null);
                }}
              >
                {t('cancel')}
              </Button>
              <Button
                variant="destructive"
                disabled={remove.isPending}
                onClick={() => {
                  remove.mutate(deleting.name);
                }}
              >
                {t('settingsRoleDelete')}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      ) : null}
    </section>
  );
}

function RoleEditorDialog({
  editorKey,
  store,
  onCreated,
  mode,
  role,
  permissions,
  onClose,
  onSaved,
}: Readonly<{
  editorKey: string;
  store: typeof roleSaves;
  onCreated: (name: string) => void;
  mode: 'create' | 'edit' | 'view';
  role: RoleDefinition | null;
  permissions: string[];
  onClose: () => void;
  onSaved: () => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const readOnly = mode === 'view';
  const id = useId();
  const queryClient = useQueryClient();
  const isCurrent = () =>
    mode !== 'edit' || editStores.get(queryClient)?.get(editorKey)?.store === store;
  const feedback = useSaveFeedback(store, {
    editorKey,
    operation: mode === 'create' ? 'createRole' : 'updateRole',
    onClose,
    request: async (input) => {
      if (mode === 'create') {
        await api.createRole(input);
        onCreated(input.name);
      } else if (mode === 'edit' && isCurrent()) {
        await api.updateRole(input.name, input.permissions);
      }
    },
    onSaved: () => {
      if (!isCurrent()) return;
      toast.success(t(mode === 'create' ? 'settingsRoleCreated' : 'settingsRoleUpdated'));
      onSaved();
    },
  });
  const { busy, draft, failure, attempt } = feedback;
  const [name, setName] = useState(draft?.name ?? role?.name ?? '');
  const [selection, setSelection] = useState(() => ({
    values: draft?.permissions ?? role?.permissions ?? [],
    removed: draft?.permissionsRemoved ?? false,
  }));
  const available = new Set(permissions);
  const selected = selection.values.filter((permission) => available.has(permission));
  // Drop stale checks permanently, even if a grant returns while the dialog is open.
  if (selected.length !== selection.values.length) {
    setSelection({ values: selected, removed: true });
  }
  const toggle = (permission: string) => {
    feedback.clear('permissions');
    setSelection({
      values: selected.includes(permission)
        ? selected.filter((item) => item !== permission)
        : [...selected, permission],
      removed: false,
    });
  };
  const groups = groupPermissions(permissions);
  const invalidName = mode === 'create' && (name.length < 2 || !ROLE_NAME_PATTERN.test(name));
  const localNameError = attempt && invalidName ? t('settingsRoleNameInvalid') : null;
  const remoteNameError = failure?.target === 'name' ? t(failure.message) : null;
  const nameError = localNameError !== null ? localNameError : remoteNameError;
  const nameHelp = nameError ? `${id}-hint ${id}-error` : `${id}-hint`;
  const nameDescribedBy = mode === 'create' ? nameHelp : undefined;
  const missingPermissions = attempt > 0 && !selected.length;
  const localPermissionsError =
    missingPermissions && groups.length > 0 ? t('settingsRolePermissionsRequired') : null;
  const remotePermissionsError = failure?.target === 'permissions' ? t(failure.message) : null;
  const permissionsError =
    localPermissionsError !== null ? localPermissionsError : remotePermissionsError;
  const scopeDescription = [
    `${id}-scope-hint`,
    selection.removed && `${id}-scope-change`,
    permissionsError && `${id}-scope-error`,
  ]
    .filter(Boolean)
    .join(' ');

  const submit = () => {
    if (readOnly || busy) return;
    if (invalidName || !selected.length) {
      feedback.invalid();
      return;
    }
    feedback.submit({
      name,
      permissions: [...selected].sort((left, right) => left.localeCompare(right)),
    });
  };

  const dismiss = () => {
    feedback.dismiss({ name, permissions: selected, permissionsRemoved: selection.removed });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) dismiss();
      }}
    >
      <DialogContent
        onOpenAutoFocus={feedback.onOpenAutoFocus}
        className="flex max-h-[90dvh] flex-col gap-4 overflow-hidden sm:max-w-2xl"
      >
        <DialogHeader className="shrink-0">
          <DialogTitle>
            {mode === 'create' ? t('settingsRoleCreateTitle') : t('settingsRoleEditTitle')}
          </DialogTitle>
          <DialogDescription>{t(editorDescriptionKey(mode))}</DialogDescription>
        </DialogHeader>

        <div
          ref={feedback.region}
          className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto pr-1"
        >
          <label htmlFor={`${id}-name`} className="flex flex-col gap-1.5 text-sm">
            <span className="font-medium">{t('settingsRoleName')}</span>
            <Input
              id={`${id}-name`}
              aria-required={mode === 'create'}
              aria-invalid={Boolean(nameError)}
              aria-describedby={nameDescribedBy}
              value={name}
              onChange={(event) => {
                feedback.clear('name');
                setName(event.target.value);
              }}
              disabled={busy || mode !== 'create'}
              maxLength={64}
            />
          </label>
          {mode === 'create' ? (
            <p id={`${id}-hint`} className="-mt-2 text-xs text-muted-foreground">
              {t('settingsRoleNameHint')}
            </p>
          ) : null}
          {nameError ? (
            <p key={attempt} id={`${id}-error`} role="alert" className="-mt-2 text-sm text-danger">
              {nameError}
            </p>
          ) : null}

          <fieldset
            tabIndex={-1}
            aria-labelledby={`${id}-scopes`}
            aria-invalid={missingPermissions || Boolean(permissionsError)}
            aria-describedby={scopeDescription}
            className="m-0 flex min-w-0 shrink-0 flex-col gap-3 rounded-sm border-0 p-0 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
          >
            <p id={`${id}-scopes`} className="text-sm font-medium">
              {t('settingsRoleScopes')}
            </p>
            <p
              id={`${id}-scope-hint`}
              role={missingPermissions && !groups.length ? 'alert' : undefined}
              className="-mt-1 text-xs text-muted-foreground"
            >
              {t(groups.length ? 'settingsRoleScopesHint' : 'settingsRoleNoScopes')}
            </p>
            {selection.removed ? (
              <output id={`${id}-scope-change`} className="text-sm">
                {t('rolesPermissionsDeselected')}
              </output>
            ) : null}
            {permissionsError ? (
              <p
                key={attempt}
                id={`${id}-scope-error`}
                role="alert"
                className="text-sm text-danger"
              >
                {permissionsError}
              </p>
            ) : null}
            <div className="flex flex-col gap-4">
              {groups.map(([group, items]) => (
                <fieldset key={group} className="flex flex-col gap-2">
                  <legend className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
                    {permissionGroupLabel(group, language)}
                  </legend>
                  <div className="grid gap-2 sm:grid-cols-2">
                    {items.map((permission) => (
                      <PermissionCheckbox
                        key={permission}
                        permission={permission}
                        checked={selected.includes(permission)}
                        disabled={busy || readOnly}
                        onCheckedChange={() => {
                          toggle(permission);
                        }}
                      />
                    ))}
                  </div>
                </fieldset>
              ))}
            </div>
          </fieldset>

          {failure?.target === 'form' ? (
            <p
              key={`save-${String(attempt)}`}
              role="alert"
              data-save-error
              tabIndex={-1}
              className="rounded-sm text-sm text-danger focus-visible:outline-2 focus-visible:outline-ring"
            >
              {t(failure.message)}
            </p>
          ) : null}
        </div>

        <DialogFooter className="shrink-0">
          <Button variant="outline" onClick={busy ? dismiss : feedback.reset}>
            {readOnly ? t('close') : t('cancel')}
          </Button>
          {!readOnly ? (
            <Button disabled={busy} onClick={submit}>
              {mode === 'create' ? t('settingsRoleCreateSubmit') : t('settingsSave')}
            </Button>
          ) : null}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

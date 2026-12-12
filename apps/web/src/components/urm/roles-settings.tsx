import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Plus, Trash2 } from 'lucide-react';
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
import { PermissionCheckbox } from './permission-checkbox';
import { QueryBoundary } from './states';
import { usePermissionSelection } from './use-permission-selection';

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
            <span className="rounded border border-border px-1.5 py-0.5 text-[11px] text-muted-foreground">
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
      cell: (role) => {
        const label = roleName(role, language);
        return (
          <div className="flex items-center gap-1">
            <Button
              variant="outline"
              size="sm"
              aria-label={
                role.builtin
                  ? t('settingsRoleViewAria', { name: label })
                  : t('settingsRoleEditAria', { name: label })
              }
              onClick={() => {
                onEdit({ mode: role.builtin ? 'view' : 'edit', role });
              }}
            >
              {role.builtin ? t('settingsRoleView') : t('settingsRoleEdit')}
            </Button>
            {!role.builtin ? (
              <Button
                variant="ghost"
                size="icon-sm"
                className="text-muted-foreground hover:text-danger"
                aria-label={t('settingsRoleDeleteAria', { name: label })}
                onClick={() => {
                  onDelete(role);
                }}
              >
                <Trash2 />
              </Button>
            ) : null}
          </div>
        );
      },
    },
  ];
}

export function RolesSettings() {
  const t = useText();
  const { language } = useLanguage();
  const { me } = useSession();
  const queryClient = useQueryClient();
  const [editor, setEditor] = useState<Editor | null>(null);
  const [deleting, setDeleting] = useState<RoleDefinition | null>(null);

  const roles = useQuery({
    queryKey: ['settings', 'roles'],
    queryFn: api.listRoles,
  });

  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: ['settings', 'roles'] });
    void queryClient.invalidateQueries({ queryKey: ['auth', 'me'] });
  };

  const create = useMutation({
    mutationFn: (input: { name: string; permissions: string[] }) => api.createRole(input),
    onSuccess: () => {
      toast.success(t('settingsRoleCreated'));
      setEditor(null);
      refresh();
    },
    onError: (error: unknown) => {
      toast.error(
        error instanceof ApiError && error.status === 409
          ? t('settingsRoleExists')
          : t('settingsRoleCreateFailed'),
      );
    },
  });

  const update = useMutation({
    mutationFn: (input: { name: string; permissions: string[] }) =>
      api.updateRole(input.name, input.permissions),
    onSuccess: () => {
      toast.success(t('settingsRoleUpdated'));
      setEditor(null);
      refresh();
    },
    onError: (error: unknown) => {
      toast.error(
        error instanceof ApiError && error.status === 409
          ? t('settingsRoleLockout')
          : t('settingsRoleUpdateFailed'),
      );
    },
  });

  const remove = useMutation({
    mutationFn: (name: string) => api.deleteRole(name),
    onSuccess: () => {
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
            setEditor({ mode: 'create' });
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
              columns={roleColumns(
                t,
                language,
                sortedRoles,
                me?.role ?? undefined,
                setEditor,
                setDeleting,
              )}
            />
          );
        }}
      </QueryBoundary>

      <p className="text-xs text-muted-foreground">{t('settingsRolesSystemHint')}</p>

      {editor ? (
        <RoleEditorDialog
          key={`${editor.mode}-${editor.mode === 'create' ? 'new' : editor.role.name}`}
          mode={editor.mode}
          role={editor.mode === 'create' ? null : editor.role}
          permissions={permissionsForEditor}
          busy={create.isPending || update.isPending}
          onClose={() => {
            setEditor(null);
          }}
          onSave={(input) => {
            if (editor.mode === 'create') create.mutate(input);
            else if (editor.mode === 'edit') update.mutate(input);
          }}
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
  mode,
  role,
  permissions,
  busy,
  onClose,
  onSave,
}: Readonly<{
  mode: 'create' | 'edit' | 'view';
  role: RoleDefinition | null;
  permissions: string[];
  busy: boolean;
  onClose: () => void;
  onSave: (input: { name: string; permissions: string[] }) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const readOnly = mode === 'view';
  const [name, setName] = useState(role?.name ?? '');
  const [error, setError] = useState<string | null>(null);
  const { selected, toggle } = usePermissionSelection(role?.permissions ?? [], () => {
    setError(null);
  });
  const groups = groupPermissions(permissions);

  const submit = () => {
    if (readOnly) return;
    if (mode === 'create' && (name.length < 2 || !ROLE_NAME_PATTERN.test(name))) {
      setError(t('settingsRoleNameInvalid'));
      return;
    }
    if (selected.length === 0) {
      setError(t('settingsRolePermissionsRequired'));
      return;
    }
    onSave({ name, permissions: [...selected].sort((left, right) => left.localeCompare(right)) });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="flex max-h-[90dvh] flex-col gap-4 overflow-hidden sm:max-w-2xl">
        <DialogHeader className="shrink-0">
          <DialogTitle>
            {mode === 'create' ? t('settingsRoleCreateTitle') : t('settingsRoleEditTitle')}
          </DialogTitle>
          <DialogDescription>{t(editorDescriptionKey(mode))}</DialogDescription>
        </DialogHeader>

        <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto pr-1">
          <label htmlFor="settings-role-name" className="flex flex-col gap-1.5 text-sm">
            <span className="font-medium">{t('settingsRoleName')}</span>
            <Input
              id="settings-role-name"
              value={name}
              onChange={(event) => {
                setError(null);
                setName(event.target.value);
              }}
              disabled={mode !== 'create'}
              maxLength={64}
              autoFocus={mode === 'create'}
            />
          </label>
          {mode === 'create' ? (
            <p id="settings-role-name-hint" className="-mt-2 text-xs text-muted-foreground">
              {t('settingsRoleNameHint')}
            </p>
          ) : null}

          <div className="flex min-h-0 flex-col gap-3">
            <p className="text-sm font-medium">{t('settingsRoleScopes')}</p>
            <p className="-mt-1 text-xs text-muted-foreground">{t('settingsRoleScopesHint')}</p>
            <div className="flex flex-col gap-4">
              {groups.length === 0 ? (
                <p className="text-sm text-muted-foreground">{t('settingsRoleNoScopes')}</p>
              ) : (
                groups.map(([group, items]) => (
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
                          disabled={readOnly}
                          onCheckedChange={() => {
                            toggle(permission);
                          }}
                        />
                      ))}
                    </div>
                  </fieldset>
                ))
              )}
            </div>
          </div>

          {error ? (
            <p role="alert" className="text-xs text-danger">
              {error}
            </p>
          ) : null}
        </div>

        <DialogFooter className="shrink-0">
          <Button variant="outline" onClick={onClose}>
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

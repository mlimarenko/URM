import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ApiError, type RoleDefinition, type VersionInfo } from '@/api';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { toasts } from '@/test/test-doubles';
import * as RouteModule from './settings';

const { putGroupRoleMappings, createRole, updateRole, deleteRole } = vi.hoisted(() => ({
  putGroupRoleMappings: vi.fn(),
  createRole: vi.fn(),
  updateRole: vi.fn(),
  deleteRole: vi.fn(),
}));
const sessionGrants = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  const state = { manage: true, cleanup: false, version: 0 };
  return {
    state,
    set(grant: { manage?: boolean; cleanup?: boolean }) {
      if (grant.manage !== undefined) state.manage = grant.manage;
      if (grant.cleanup !== undefined) state.cleanup = grant.cleanup;
      state.version += 1;
      for (const listener of listeners) listener();
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
});

vi.mock('sonner', async () => (await import('@/test/test-doubles')).sonner);

vi.mock('@tanstack/react-router', () => createRouterMock({ pathname: '/settings' }));

vi.mock('@/hooks/use-session', () =>
  Promise.all([import('@/test/test-doubles'), import('react')]).then(([doubles, react]) => ({
    ...doubles.sessionModule,
    useSession: () => {
      // The session value in the app comes from `auth/me`; a refetch after a
      // role change re-renders every consumer, so the double does the same.
      react.useSyncExternalStore(
        (listener) => sessionGrants.subscribe(listener),
        () => sessionGrants.state.version,
      );
      return {
        can: (permission: string) => {
          if (permission === 'settings.manage') return sessionGrants.state.manage;
          if (permission === 'runs.data.cleanup') return sessionGrants.state.cleanup;
          return false;
        },
        me: {
          role: 'urm-admin',
          permissions: ['settings.manage', 'people.read', 'people.create', 'runs.read'],
        },
        query: {},
      };
    },
  })),
);

vi.mock('@/components/urm/app-shell', () => appShellMock);

vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    getGroupRoleMappings: vi.fn(),
    getBranding: vi.fn(async () => (await import('@/test/branding')).brandingFixture),
    listRoles: vi.fn(),
    getVersion: vi.fn().mockResolvedValue({
      name: 'urm-api',
      version: '0.1.0',
      revision: 'test',
      built_at: null,
    } satisfies VersionInfo),
    putGroupRoleMappings,
    getRetention: vi.fn(),
    getRetentionHistory: vi.fn(),
    listApiTokens: vi.fn().mockResolvedValue([]),
    createApiToken: vi.fn(),
    revokeApiToken: vi.fn(),
    createRole,
    updateRole,
    deleteRole,
  }),
);

import { api } from '@/api';
import { applyConsentIdentity, resetConsentStore } from '@/telemetry/consent';

const roles: RoleDefinition[] = [
  {
    name: 'urm-admin',
    permissions: ['settings.manage', 'people.read', 'runs.read'],
    builtin: true,
  },
  {
    name: 'urm-operator',
    permissions: ['people.read', 'runs.read'],
    builtin: true,
  },
  { name: 'urm-readonly', permissions: ['people.read'], builtin: true },
  { name: 'viewer', permissions: ['people.read'], builtin: false },
];

beforeEach(() => {
  vi.clearAllMocks();
  resetConsentStore();
  sessionGrants.set({ manage: true, cleanup: false });
  vi.stubGlobal(
    'fetch',
    vi.fn(
      () =>
        new Response(JSON.stringify({ consent: 'denied' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
    ),
  );
  applyConsentIdentity({ kind: 'account', subject: 'test-admin' });
  localStorage.setItem('urm.language', 'ru');
  vi.mocked(api.getGroupRoleMappings).mockResolvedValue([
    { group_name: 'urm-admin', role: 'urm-admin' },
  ]);
  vi.mocked(api.listRoles).mockResolvedValue(roles);
  vi.mocked(api.createRole).mockImplementation(({ name, permissions: granted }) =>
    Promise.resolve({
      name,
      permissions: [...granted].sort(),
      builtin: false,
    }),
  );
  vi.mocked(api.updateRole).mockImplementation((name, granted) =>
    Promise.resolve({
      name,
      permissions: [...granted].sort(),
      builtin: false,
    }),
  );
  vi.mocked(api.deleteRole).mockResolvedValue(null);
});

/** Добавляет строку и вписывает в неё имя группы. */
async function addGroupRow(name: string) {
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByRole('button', { name: 'Добавить' }));
  const inputs = screen.getAllByLabelText(/^Группа SSO/);
  const input = inputs.at(-1);
  if (!input) throw new Error('новая строка группы не появилась');
  await userEvent.type(input, name);
}

describe('settings group mappings', () => {
  it('offers only the personal telemetry tab without settings.manage', async () => {
    sessionGrants.set({ manage: false });
    renderRoutePage(RouteModule);

    expect(screen.getByRole('tab', { name: 'Личные' })).toHaveAttribute('aria-selected', 'true');
    expect(screen.queryByRole('tab', { name: 'Доступ' })).toBeNull();
    expect(api.getGroupRoleMappings).not.toHaveBeenCalled();
    expect(
      await screen.findByRole('checkbox', { name: 'Отправлять телеметрию' }),
    ).not.toBeChecked();
  });

  it('moves between tabs with arrow keys and one Tab stop', async () => {
    renderRoutePage(RouteModule);
    const access = screen.getByRole('tab', { name: 'Доступ' });
    const personal = screen.getByRole('tab', { name: 'Личные' });
    access.focus();
    expect(access).toHaveAttribute('tabindex', '0');
    expect(personal).toHaveAttribute('tabindex', '-1');

    await userEvent.keyboard('{ArrowRight}');
    const tokens = screen.getByRole('tab', { name: 'API-токены' });
    expect(tokens).toHaveFocus();
    expect(tokens).toHaveAttribute('aria-selected', 'true');
    expect(access).toHaveAttribute('tabindex', '-1');

    await userEvent.keyboard('{ArrowLeft}');
    expect(access).toHaveFocus();
    expect(access).toHaveAttribute('aria-selected', 'true');
  });

  it('does not request retention without cleanup permission', async () => {
    renderRoutePage(RouteModule);
    await screen.findByRole('textbox', { name: 'Группа SSO, строка 1' });
    expect(api.getRetention).not.toHaveBeenCalled();
    expect(api.getRetentionHistory).not.toHaveBeenCalled();
    expect(screen.queryByText('Хранение данных запусков')).not.toBeInTheDocument();
  });
  it('closes a protected panel that was open when settings.manage is lost', async () => {
    const panels = [
      { tab: 'Доступ', marker: () => screen.queryByRole('region', { name: 'Группы SSO' }) },
      { tab: 'API-токены', marker: () => screen.queryByRole('button', { name: 'Создать токен' }) },
      { tab: 'Оформление', marker: () => screen.queryByText('Цветовая палитра') },
    ] as const;

    for (const panel of panels) {
      const view = renderRoutePage(RouteModule);
      await userEvent.click(screen.getByRole('tab', { name: panel.tab }));
      await waitFor(() => {
        expect(panel.marker()).toBeVisible();
      });

      sessionGrants.set({ manage: false });

      await waitFor(() => {
        expect(panel.marker()).toBeNull();
      });
      expect(screen.getByRole('tab', { name: 'Личные' })).toHaveAttribute('aria-selected', 'true');
      expect(screen.queryByRole('tab', { name: panel.tab })).toBeNull();
      view.unmount();
      sessionGrants.set({ manage: true });
    }
  });

  it('starts with access settings and preserves a draft while secondary sections are opened', async () => {
    renderRoutePage(RouteModule);
    const input = await screen.findByRole('textbox', { name: 'Группа SSO, строка 1' });
    await userEvent.clear(input);
    await userEvent.type(input, 'platform-admins');
    expect(screen.getByRole('button', { name: 'Сохранить' })).toBeEnabled();
    const appearance = screen.getByRole('tab', { name: 'Оформление' });
    expect(appearance).toHaveAttribute('aria-selected', 'false');
    await userEvent.click(appearance);
    expect(appearance).toHaveAttribute('aria-selected', 'true');
    await userEvent.click(screen.getByRole('tab', { name: 'Доступ' }));
    const restored = await screen.findByRole('textbox', { name: 'Группа SSO, строка 1' });
    expect(restored).toHaveValue('platform-admins');
    expect(screen.getByRole('button', { name: 'Сохранить' })).toBeEnabled();
  });
  it('keeps the mapping save within the SSO section and shows system roles separately', async () => {
    renderRoutePage(RouteModule);
    const section = screen.getByRole('region', { name: 'Группы SSO' });
    expect(within(section).getByRole('button', { name: 'Сохранить' })).toBeDisabled();
    const table = await within(section).findByRole('table', { name: 'Группы SSO' });
    expect(within(table).getByRole('textbox', { name: 'Группа SSO, строка 1' })).toHaveValue(
      'urm-admin',
    );
    const rights = screen.getByRole('region', { name: 'Роли и права' });
    const role = await within(rights).findByText('Администратор');
    expect(role).toBeInTheDocument();
    expect(within(rights).getByRole('table', { name: 'Роли и права' })).toBeVisible();
    expect(within(rights).getAllByText('Системная')).toHaveLength(3);
    expect(within(rights).queryByRole('button', { name: 'Удалить роль Администратор' })).toBeNull();

    await userEvent.click(within(rights).getByRole('button', { name: 'Права роли Администратор' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('checkbox', { name: 'Просмотр запусков' })).toBeChecked();
    expect(within(dialog).getByRole('checkbox', { name: 'Просмотр запусков' })).toBeDisabled();
  });

  it('filters roles by a visible option and returns focus to the column trigger', async () => {
    renderRoutePage(RouteModule);
    const rights = screen.getByRole('region', { name: 'Роли и права' });
    const table = await within(rights).findByRole('table', { name: 'Роли и права' });
    const trigger = within(table).getByRole('button', { name: 'Фильтр: Роль URM' });

    await userEvent.click(trigger);
    const filter = await screen.findByRole('dialog', { name: 'Фильтр: Роль URM' });
    expect(within(filter).queryByRole('textbox')).toBeNull();
    await userEvent.click(within(filter).getByRole('checkbox', { name: 'Оператор' }));
    await userEvent.click(within(filter).getByRole('button', { name: 'Применить' }));

    expect(within(table).getByText('Оператор')).toBeVisible();
    expect(within(table).queryByText('Администратор')).toBeNull();
    await waitFor(() => {
      expect(trigger).toHaveFocus();
    });
  });

  it('creates a custom role with the selected scopes', async () => {
    renderRoutePage(RouteModule);
    const rights = screen.getByRole('region', { name: 'Роли и права' });
    await userEvent.click(within(rights).getByRole('button', { name: 'Создать роль' }));
    const dialog = await screen.findByRole('dialog');
    await userEvent.type(within(dialog).getByLabelText('Имя роли'), 'finance-approver');
    await userEvent.click(within(dialog).getByRole('checkbox', { name: 'Просмотр запусков' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Создать' }));

    await waitFor(() => {
      expect(createRole).toHaveBeenCalledWith({
        name: 'finance-approver',
        permissions: ['runs.read'],
      });
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it('edits and deletes only a custom role', async () => {
    renderRoutePage(RouteModule);
    const rights = screen.getByRole('region', { name: 'Роли и права' });
    await userEvent.click(
      await within(rights).findByRole('button', { name: 'Изменить роль viewer' }),
    );
    let dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByLabelText('Имя роли')).toBeDisabled();
    await userEvent.click(within(dialog).getByRole('checkbox', { name: 'Создание человека' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Сохранить' }));
    await waitFor(() => {
      expect(updateRole).toHaveBeenCalledWith('viewer', ['people.create', 'people.read']);
    });

    await userEvent.click(within(rights).getByRole('button', { name: 'Удалить роль viewer' }));
    dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Удалить' }));
    await waitFor(() => {
      expect(deleteRole).toHaveBeenCalledWith('viewer');
    });
  });
  it('shows specific 409 messages for duplicate and lockout', async () => {
    vi.mocked(api.createRole).mockRejectedValueOnce(new ApiError(409, 'exists'));
    renderRoutePage(RouteModule);
    const rights = screen.getByRole('region', { name: 'Роли и права' });
    await userEvent.click(within(rights).getByRole('button', { name: 'Создать роль' }));
    let dialog = await screen.findByRole('dialog');
    await userEvent.type(within(dialog).getByLabelText('Имя роли'), 'finance-approver');
    await userEvent.click(within(dialog).getByRole('checkbox', { name: 'Просмотр запусков' }));
    await userEvent.click(within(dialog).getByRole('button', { name: 'Создать' }));
    await waitFor(() => {
      expect(toasts.error).toHaveBeenCalledWith('Роль с таким именем уже существует.');
    });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Отмена' }));

    vi.mocked(api.updateRole).mockRejectedValueOnce(new ApiError(409, 'lockout'));
    await userEvent.click(within(rights).getByRole('button', { name: 'Изменить роль viewer' }));
    dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Сохранить' }));
    await waitFor(() => {
      expect(toasts.error).toHaveBeenCalledWith(
        'Нельзя убрать последний доступ администратора: останется ни одной группы с управлением настройками.',
      );
    });
  });

  it('rejects a group name with `=` before the server sees it', async () => {
    await addGroupRow('team=dev');
    await userEvent.click(screen.getByRole('button', { name: /Сохранить/ }));

    expect(await screen.findByText('Знак «=» в имени группы недопустим')).toBeInTheDocument();
    expect(putGroupRoleMappings).not.toHaveBeenCalled();
  });

  it('moves focus to a repeated group and associates the error with its field', async () => {
    await addGroupRow('urm-admin');
    screen.getByRole('button', { name: 'Сохранить' }).focus();
    await userEvent.keyboard('{Enter}');

    expect(await screen.findByText('Группа уже добавлена')).toBeInTheDocument();
    const group = screen.getByRole('textbox', { name: 'Группа SSO, строка 2' });
    expect(group).toHaveFocus();
    expect(group).toHaveAttribute('aria-invalid', 'true');
    expect(group).toHaveAccessibleDescription(/Группа уже добавлена/);
    expect(putGroupRoleMappings).not.toHaveBeenCalled();
  });

  it('shows a Russian message for a server rejection instead of the server text', async () => {
    putGroupRoleMappings.mockRejectedValueOnce(
      new ApiError(400, 'group_name must not contain `=`'),
    );
    await addGroupRow('team-dev');
    await userEvent.click(screen.getByRole('button', { name: /Сохранить/ }));

    await waitFor(() => {
      expect(toasts.error).toHaveBeenCalledWith(
        'Не удалось сохранить настройки. Проверьте значения и повторите.',
      );
    });
    expect(toasts.error).not.toHaveBeenCalledWith('group_name must not contain `=`');
  });
});

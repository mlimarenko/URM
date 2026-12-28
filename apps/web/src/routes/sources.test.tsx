import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ApiError, type Provider, type Source } from '@/api';
import { renderWithProviders } from '@/test/render';
import { toasts } from '@/test/test-doubles';
import { renderRoutePage } from '@/test/render-route';
import * as RouteModule from './sources';

vi.mock('sonner', async () => (await import('@/test/test-doubles')).sonner);

vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    listProviders: vi.fn(),
    listSecrets: vi.fn(),
    createSource: vi.fn(),
    updateSource: vi.fn(),
    listSources: vi.fn(),
    syncSource: vi.fn(),
    deleteSource: vi.fn(),
    readResource: vi.fn(),
  }),
);

vi.mock('@tanstack/react-router', async () => {
  const { useSyncExternalStore } = await import('react');
  const router = createRouterMock({ pathname: '/sources' });
  const subscribe = (notify: () => void) => {
    window.addEventListener('popstate', notify);
    return () => window.removeEventListener('popstate', notify);
  };
  return {
    ...router,
    createFileRoute: () => (options: unknown) => ({
      options,
      fullPath: '/sources',
      useSearch: () => {
        const search = useSyncExternalStore(subscribe, () => window.location.search);
        return Object.fromEntries(new URLSearchParams(search));
      },
    }),
    useNavigate:
      () =>
      async ({ search }: { search: Record<string, unknown> }) => {
        const params = new URLSearchParams();
        for (const [key, value] of Object.entries(search)) {
          if (value !== undefined) params.set(key, String(value));
        }
        window.history.pushState(null, '', `?${params}`);
        window.dispatchEvent(new PopStateEvent('popstate'));
      },
  };
});
vi.mock('@/components/urm/app-shell', () => appShellMock);

vi.mock('@/hooks/use-session', () => import('@/test/test-doubles').then((m) => m.sessionModule));

import { api } from '@/api';
import { SourceDialog } from './sources';

// jsdom has no Pointer Events implementation; Radix Select calls it on open.
beforeAll(() => {
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.setPointerCapture = () => undefined;
  Element.prototype.releasePointerCapture = () => undefined;
  Element.prototype.scrollIntoView = () => undefined;
});

describe('source row actions', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.listSources).mockResolvedValue([missingProviderSource]);
    vi.mocked(api.listProviders).mockResolvedValue([]);
  });

  it('keeps configuration primary and deletion behind a confirmed menu action', async () => {
    renderRoutePage(RouteModule);
    expect(await screen.findByRole('button', { name: 'Настроить' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Удалить' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Синхронизировать' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Действия: legacy' }));
    expect(await screen.findByRole('menuitem', { name: 'Синхронизировать' })).toBeEnabled();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Удалить' }));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Удалить источник' })).toBeDisabled();
    expect(api.deleteSource).not.toHaveBeenCalled();
  });

  it('keeps queued status visible without opening the menu and blocks a second request', async () => {
    vi.mocked(api.listSources).mockResolvedValue([
      { ...missingProviderSource, sync_requested_at: '2026-01-01T00:00:00Z' },
    ]);
    renderRoutePage(RouteModule);
    expect(await screen.findByText('В очереди')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Действия: legacy' }));
    expect(await screen.findByRole('menuitem', { name: 'В очереди' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(api.syncSource).not.toHaveBeenCalled();
  });

  it('confirms eligible selected sources and reports individual failures', async () => {
    vi.mocked(api.listSources).mockResolvedValue([
      missingProviderSource,
      { ...missingProviderSource, name: 'second' },
      { ...missingProviderSource, name: 'queued', sync_requested_at: '2026-01-01T00:00:00Z' },
    ]);
    vi.mocked(api.syncSource)
      .mockResolvedValueOnce(undefined as never)
      .mockRejectedValueOnce(new Error('failed'));
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('checkbox', { name: 'legacy' }));
    await userEvent.click(screen.getByRole('checkbox', { name: 'second' }));
    expect(screen.getByRole('checkbox', { name: 'queued' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Синхронизировать' }));
    expect(api.syncSource).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('dialog').querySelector('button:last-child')!);
    await waitFor(() => {
      expect(api.syncSource).toHaveBeenCalledTimes(2);
      expect(toasts.error).toHaveBeenCalledWith(expect.stringContaining('second'));
    });
  });

  it('offers resources and a real probe only when the provider supports them', async () => {
    vi.mocked(api.listProviders).mockResolvedValue([
      { ...provider, kind: 'gone', resources: { version: 1, probe: true, types: [] } },
    ]);
    vi.mocked(api.readResource).mockResolvedValue({
      id: 'ticket',
      status: 'succeeded',
      expires_at: '',
      error: null,
      result: {
        status: 'ok',
        freshness: { origin: 'live', observed_at: '2026-01-01T00:00:00Z', expires_at: null },
      },
    });
    renderRoutePage(RouteModule);
    expect(await screen.findByRole('link', { name: 'Ресурсы' })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Действия: legacy' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Проверить' }));
    await waitFor(() => {
      expect(api.readResource).toHaveBeenCalledWith('legacy', {
        kind: 'probe',
        source_id: missingProviderSource.id,
      });
    });
  });
});

describe('source column filters', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.listProviders).mockResolvedValue([]);
    localStorage.clear();
    window.history.replaceState(null, '', '/sources');
  });

  it('filters the full local collection before paging and resets to every source', async () => {
    const many = Array.from({ length: 32 }, (_, index) => ({
      ...missingProviderSource,
      id: `00000000-0000-4000-8000-${String(index + 1).padStart(12, '0')}`,
      name: `source-${String(index + 1).padStart(3, '0')}`,
    }));
    vi.mocked(api.listSources).mockResolvedValue(many);
    renderRoutePage(RouteModule);
    expect(await screen.findByText('1–25 из 32')).toBeVisible();
    expect(screen.queryByText('source-030')).toBeNull();

    // The match sits on the second page: local filtering must reach beyond the slice.
    await applyTextFilter('Источник', 'source-030');
    expect(JSON.parse(new URLSearchParams(window.location.search).get('filters') ?? '{}')).toEqual({
      source: { text: 'source-030' },
    });
    expect(await screen.findByRole('button', { name: 'Действия: source-030' })).toBeVisible();
    expect(screen.getByText('1–1 из 1')).toBeVisible();
    expect(screen.getAllByRole('row')).toHaveLength(2);

    await userEvent.click(screen.getByRole('button', { name: 'Сбросить фильтры' }));
    expect(await screen.findByText('1–25 из 32')).toBeVisible();
    expect(new URLSearchParams(window.location.search).has('filters')).toBe(false);
  });

  it('filters by the displayed sync state and shows nothing for an impossible value', async () => {
    vi.mocked(api.listSources).mockResolvedValue([
      {
        ...missingProviderSource,
        name: 'queued-source',
        sync_requested_at: '2026-02-01T00:00:00Z',
      },
      { ...missingProviderSource, name: 'idle-source' },
    ]);
    renderRoutePage(RouteModule);
    await screen.findByText('queued-source');

    // Identity stays locked, optional metadata is genuinely hideable.
    await userEvent.click(screen.getByRole('button', { name: 'Колонки' }));
    expect(screen.getByRole('menuitemcheckbox', { name: 'Источник' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(
      await screen.findByRole('menuitemcheckbox', { name: 'Синхронизация источника' }),
    ).toBeEnabled();
    expect(screen.getByRole('menuitemcheckbox', { name: 'Проверка соединения' })).toBeEnabled();
    await userEvent.keyboard('{Escape}');

    await applyChoiceFilter('Синхронизация источника', 'В очереди');
    expect(await screen.findByText('queued-source')).toBeVisible();
    expect(screen.queryByText('idle-source')).toBeNull();
    expect(screen.getByRole('button', { name: 'Действия: queued-source' })).toBeVisible();

    await applyTextFilter('Источник', 'no-such-source');
    expect(await screen.findByText('Ничего не найдено')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Сбросить фильтры' }));
    expect(await screen.findByText('1–2 из 2')).toBeVisible();
  });
});

async function openColumnFilter(column: string) {
  await userEvent.click(await screen.findByRole('button', { name: `Фильтр: ${column}` }));
}

async function applyTextFilter(column: string, value: string) {
  await openColumnFilter(column);
  await userEvent.type(screen.getByRole('textbox', { name: column }), value);
  await userEvent.click(screen.getByRole('button', { name: 'Применить' }));
}

async function applyChoiceFilter(column: string, option: string) {
  await openColumnFilter(column);
  await userEvent.click(screen.getByRole('checkbox', { name: option }));
  await userEvent.click(screen.getByRole('button', { name: 'Применить' }));
}

const provider: Provider = {
  package: 'urm_source_ldap',
  ...mockPluginIdentity,
  kind: 'directory.ldap',
  config_schema: { type: 'object', properties: { note: { type: 'string' } } },
};

const missingProviderSource: Source = {
  id: '00000000-0000-4000-8000-000000000001',
  name: 'legacy',
  kind: 'gone',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
};

function renderDialog(source: Source | null = null) {
  return renderWithProviders(<SourceDialog open onOpenChange={vi.fn()} source={source} />);
}

describe('source dialog', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.listProviders).mockResolvedValue([provider]);
    vi.mocked(api.listSecrets).mockResolvedValue([]);
  });

  it('lets a user choose the connection by service name rather than a plugin identifier', async () => {
    vi.mocked(api.listProviders).mockResolvedValue([
      { ...provider, kind: 'directory.ldap', package: 'directory-ldap' },
      { ...provider, kind: 'mail.stalwart', package: 'mail-stalwart' },
      { ...provider, kind: 'notify.smtp', package: 'notify-smtp' },
    ]);
    renderDialog();
    const directory = await screen.findByRole('radio', { name: 'LDAP / Active Directory' });
    expect(directory).toBeVisible();
    expect(directory).toHaveAttribute('id');
    expect(directory.closest('label')).toHaveAttribute('for', directory.id);
    expect(directory).toHaveAccessibleDescription('Люди и группы из LDAP или AD.');
    expect(screen.getByRole('radio', { name: 'Stalwart' })).toBeVisible();
    expect(screen.getByRole('radio', { name: 'SMTP' })).toBeVisible();
    expect(screen.queryByText('directory.ldap · directory-ldap')).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
    expect(screen.getByText('Люди и группы из LDAP или AD.')).toBeVisible();
    expect(api.createSource).not.toHaveBeenCalled();
  });

  it('shows all built-in services with local logos, friendly names and descriptions', async () => {
    const services = [
      ['access.github', 'urm-access-github', 'GitHub', 'Участники и доступы GitHub.'],
      [
        'access.google_workspace',
        'urm-access-google-workspace',
        'Google Workspace',
        'Группы и участники Workspace.',
      ],
      ['access.miro', 'urm-access-miro', 'Miro', 'Команды и участники Miro.'],
      [
        'access.yandex_cloud',
        'urm-access-yandex-cloud',
        'Yandex Cloud',
        'Роли и доступы в Yandex Cloud.',
      ],
      ['idp.keycloak', 'urm-idp-keycloak', 'Keycloak', 'Пользователи и группы Keycloak.'],
      [
        'directory.ldap',
        'urm-directory-ldap',
        'LDAP / Active Directory',
        'Люди и группы из LDAP или AD.',
      ],
      ['mail.stalwart', 'urm-mail-stalwart', 'Stalwart', 'Ящики и учётные записи.'],
      ['notify.smtp', 'urm-notify-smtp', 'SMTP', 'Отправка писем и напоминаний.'],
    ] as const;
    vi.mocked(api.listProviders).mockResolvedValue(
      services.map(([kind, packageName]) => ({ ...provider, kind, package: packageName })),
    );
    renderDialog();
    for (const [, , title, hint] of services) {
      const radio = await screen.findByRole('radio', { name: title });
      expect(radio).toBeVisible();
      expect(radio).toHaveAccessibleDescription(hint);
      expect(radio.closest('label')?.querySelector('img')).not.toBeNull();
    }
    expect(
      [...screen.getAllByText('Что подключаем')].filter((node) => node.closest('legend') === null),
    ).toHaveLength(1);
    expect(screen.getByRole('dialog').querySelectorAll('img')).toHaveLength(services.length);
  });

  it('shows a schema-backed fallback card for a custom module', async () => {
    vi.mocked(api.listProviders).mockResolvedValue([
      {
        ...provider,
        kind: 'example.hr',
        package: 'example-hr',
        config_schema: {
          ...provider.config_schema,
          title: 'Кадровый учёт',
          description: 'Обмен с HR.',
        },
      },
    ]);
    renderDialog();
    const custom = await screen.findByRole('radio', { name: 'Кадровый учёт' });
    expect(custom).toHaveAccessibleDescription('Обмен с HR.');
    expect(custom.closest('label')?.querySelector('img')).toBeNull();
    expect(custom.closest('label')?.querySelector('svg')).not.toBeNull();
  });

  it('shows a neutral hint instead of a blocking error before a type is chosen', async () => {
    renderDialog();
    expect(await screen.findByRole('radio', { name: 'LDAP / Active Directory' })).toBeVisible();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('collapses the type picker after selection and keeps it available without losing the name', async () => {
    vi.mocked(api.listProviders).mockResolvedValue([
      provider,
      { ...provider, kind: 'notify.smtp' },
    ]);
    renderDialog();
    await userEvent.type(screen.getByLabelText('Название'), 'Основное подключение');
    await userEvent.click(await screen.findByRole('radio', { name: 'LDAP / Active Directory' }));
    const summary = screen.getByText('Изменить', { selector: 'summary span' });
    expect(summary.closest('details')).not.toHaveAttribute('open');
    expect(summary.closest('summary')).toHaveFocus();
    expect(screen.getByLabelText('note')).toBeVisible();
    await userEvent.type(screen.getByLabelText('note'), 'Настройки каталога');
    await userEvent.click(summary);
    await userEvent.click(screen.getByRole('radio', { name: 'SMTP' }));
    expect(summary.closest('details')).not.toHaveAttribute('open');
    expect(screen.getByLabelText('Название')).toHaveValue('Основное подключение');
    expect(screen.getByLabelText('note')).toHaveValue('');
    await userEvent.type(screen.getByLabelText('note'), 'Текущие настройки');
    await userEvent.click(summary);
    await userEvent.click(screen.getByRole('radio', { name: 'SMTP' }));
    expect(summary.closest('details')).not.toHaveAttribute('open');
    expect(summary.closest('summary')).toHaveFocus();
    expect(screen.getByLabelText('note')).toHaveValue('Текущие настройки');
  });

  it('keeps the blocking message when the chosen provider has no schema', async () => {
    renderDialog(missingProviderSource);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Настройки этого подключения недоступны. Проверьте, установлен ли нужный модуль. Сохранение заблокировано.',
    );
    expect(screen.getByRole('button', { name: 'Сохранить' })).toBeDisabled();
  });

  it('explains that no module is installed instead of leaving an empty type chooser', async () => {
    vi.mocked(api.listProviders).mockResolvedValue([]);
    renderDialog();
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Нет доступных модулей подключения.',
    );
    expect(screen.getByRole('button', { name: 'Добавить источник' })).toBeDisabled();
  });

  /** Selects the directory while retaining its canonical provider ID. */
  async function openLdapDialog(name = 'ldap') {
    renderDialog();
    await userEvent.type(screen.getByLabelText('Название'), name);
    await userEvent.click(await screen.findByRole('radio', { name: 'LDAP / Active Directory' }));
  }

  it('localizes a duplicate source name instead of the server text', async () => {
    vi.mocked(api.createSource).mockRejectedValue(
      new ApiError(409, 'a source with this name already exists'),
    );
    await openLdapDialog();
    await userEvent.click(screen.getByRole('button', { name: 'Добавить источник' }));
    await waitFor(() => {
      expect(toasts.error).toHaveBeenCalledWith('Источник с таким именем уже существует.');
    });
    expect(toasts.error).not.toHaveBeenCalledWith('a source with this name already exists');
  });

  it('sends requires_person_approval when the approval checkbox is ticked on create', async () => {
    vi.mocked(api.createSource).mockResolvedValue({
      ...missingProviderSource,
      name: 'ldap',
      kind: 'directory.ldap',
      requires_person_approval: true,
    });
    await openLdapDialog();
    await userEvent.click(screen.getByText('Дополнительные настройки'));
    await userEvent.click(screen.getByRole('checkbox', { name: /Согласовывать создание/ }));
    await userEvent.click(screen.getByRole('button', { name: 'Добавить источник' }));
    await waitFor(() => {
      expect(api.createSource).toHaveBeenCalledWith(
        expect.objectContaining({
          name: 'ldap',
          kind: 'directory.ldap',
          requires_person_approval: true,
        }),
      );
    });
  });

  it('sends the unchecked approval flag on update', async () => {
    const existing: Source = { ...missingProviderSource, name: 'ad-head', kind: 'directory.ldap' };
    vi.mocked(api.updateSource).mockResolvedValue(existing);
    renderDialog(existing);
    await screen.findByText('Дополнительные настройки');
    await userEvent.click(screen.getByText('Дополнительные настройки'));
    const checkbox = screen.getByRole('checkbox', { name: /Согласовывать создание/ });
    expect(checkbox).not.toBeChecked();
    await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
    await waitFor(() => {
      expect(api.updateSource).toHaveBeenCalledWith(
        'ad-head',
        expect.objectContaining({ requires_person_approval: false }),
      );
    });
  });

  it('uses a custom module schema title without inventing a provider or changing its config', async () => {
    vi.mocked(api.listProviders).mockResolvedValue([
      {
        ...provider,
        kind: 'example.hr',
        config_schema: {
          type: 'object',
          title: 'Кадровая система',
          properties: { note: { type: 'string', title: 'Комментарий' } },
        },
      },
    ]);
    vi.mocked(api.createSource).mockResolvedValue(missingProviderSource);
    renderDialog();
    await userEvent.click(await screen.findByRole('radio', { name: /Кадровая система/ }));
    await userEvent.type(screen.getByLabelText('Название'), 'Кадровый учёт');
    await userEvent.type(screen.getByLabelText('Комментарий'), 'Проверка');
    await userEvent.click(screen.getByRole('button', { name: 'Добавить источник' }));
    await waitFor(() => {
      expect(api.createSource).toHaveBeenCalledWith({
        name: 'Кадровый учёт',
        kind: 'example.hr',
        config: { note: 'Проверка' },
        requires_person_approval: false,
      });
    });
  });

  it('renders and submits an accepted provider kind named constructor', async () => {
    vi.mocked(api.listProviders).mockResolvedValue([
      {
        ...provider,
        kind: 'constructor',
        config_schema: { ...provider.config_schema, title: 'Собственный модуль' },
      },
    ]);
    vi.mocked(api.createSource).mockResolvedValue(missingProviderSource);
    renderDialog();
    await userEvent.click(await screen.findByRole('radio', { name: /Собственный модуль/ }));
    await userEvent.type(screen.getByLabelText('Название'), 'Своё подключение');
    await userEvent.click(screen.getByRole('button', { name: 'Добавить источник' }));
    await waitFor(() => {
      expect(api.createSource).toHaveBeenCalledWith(
        expect.objectContaining({ kind: 'constructor', name: 'Своё подключение' }),
      );
    });
  });

  it('keeps a draft when a failed save is explained without a raw backend message', async () => {
    vi.mocked(api.createSource).mockRejectedValue(new ApiError(500, 'SQL transport exploded'));
    await openLdapDialog('Основной каталог');
    await userEvent.click(screen.getByRole('button', { name: 'Добавить источник' }));
    await waitFor(() => {
      expect(toasts.error).toHaveBeenCalledWith(
        'Не удалось сохранить источник. Проверьте параметры подключения и попробуйте снова.',
      );
    });
    expect(screen.getByLabelText('Название')).toHaveValue('Основной каталог');
    expect(toasts.error).not.toHaveBeenCalledWith('SQL transport exploded');
  });
});
import { mockPluginIdentity } from '@/mocks/db';

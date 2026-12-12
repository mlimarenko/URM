import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { fireEvent, screen, within, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ProcessBody } from '@/api';
import * as RouteModule from './processes';

const { createTemplate, listTemplates, getTemplate, navigate, can } = vi.hoisted(() => ({
  createTemplate: vi.fn(),
  listTemplates: vi.fn(),
  getTemplate: vi.fn(),
  navigate: vi.fn(),
  can: vi.fn<(permission: string) => boolean>(() => true),
}));

vi.mock('@/hooks/use-session', async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useSession: () => ({ can }),
}));
vi.mock('@/components/urm/process-launch-dialog', () => ({
  ProcessLaunchDialog: ({
    name,
    intent,
    open,
  }: {
    name: string;
    intent: { kind: string };
    open: boolean;
  }) => (open ? <div role="dialog" aria-label={`launch ${name} ${intent.kind}`} /> : null),
}));

vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/processes' }),
  useNavigate: () => navigate,
}));

vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    listTemplates,
    getTemplate,
    createTemplate,
  }),
);

vi.mock('@/components/urm/app-shell', () => appShellMock);

beforeEach(() => {
  vi.clearAllMocks();
  getTemplate.mockReset();
  createTemplate.mockReset();
  can.mockImplementation(() => true);
  listTemplates.mockResolvedValue([]);
  localStorage.setItem('urm.language', 'ru');
});

const system = {
  name: 'catalog-process',
  display_title: 'Системный пример',
  is_system: true,
  category: 'access',
  revision: 2,
  published: true,
  updated_at: '2026-01-01T00:00:00Z',
};
const own = { ...system, name: 'my-process', display_title: 'Мой процесс', is_system: false };

describe('process list actions', () => {
  it('opens the current published process without writing a draft', async () => {
    listTemplates.mockResolvedValue([own]);
    getTemplate.mockResolvedValue({ name: own.name, revision: 5, published: true, body: {} });
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('button', { name: 'Редактировать' }));
    await waitFor(() => {
      expect(navigate).toHaveBeenCalledExactlyOnceWith({
        to: '/processes/$name',
        params: { name: own.name },
      });
    });
    expect(getTemplate).toHaveBeenCalledExactlyOnceWith(own.name);
  });
  it('opens a draft directly without a historical query', async () => {
    listTemplates.mockResolvedValue([{ ...own, published: false }]);
    renderRoutePage(RouteModule);
    const edit = await screen.findByRole('link', { name: 'Редактировать' });
    expect(edit).toHaveAttribute('href', '/processes/$name');
    expect(edit).toHaveAttribute('data-search', 'null');
    expect(getTemplate).not.toHaveBeenCalled();
  });
  it('shows a retryable error without navigating if loading fails', async () => {
    listTemplates.mockResolvedValue([own]);
    getTemplate
      .mockRejectedValueOnce(new Error('request failed'))
      .mockResolvedValueOnce({ name: own.name, revision: 3, published: true, body: {} });
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('button', { name: 'Редактировать' }));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(navigate).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Редактировать' }));
    await waitFor(() => {
      expect(navigate).toHaveBeenCalledTimes(1);
    });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('puts own processes above the system catalog with titles and separate edit/copy controls', async () => {
    listTemplates.mockResolvedValue([system, own]);
    const { container } = renderRoutePage(RouteModule);
    const ownSection = await screen.findByRole('region', { name: 'Свои процессы' });
    const systemSection = screen.getByRole('region', { name: 'Системные процессы' });
    expect(
      ownSection.compareDocumentPosition(systemSection) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(within(ownSection).getByRole('link', { name: 'Мой процесс' })).toBeInTheDocument();
    expect(within(ownSection).getByRole('button', { name: 'Редактировать' })).toBeInTheDocument();
    expect(
      within(ownSection).queryByRole('button', { name: 'Копировать' }),
    ).not.toBeInTheDocument();
    expect(within(systemSection).getByRole('button', { name: 'Копировать' })).toBeInTheDocument();
    expect(
      within(systemSection).queryByRole('link', { name: 'Редактировать' }),
    ).not.toBeInTheDocument();
    expect(container.querySelector('a button, button a')).toBeNull();
    expect(getTemplate).not.toHaveBeenCalled();
  });

  it('opens the existing launch dialog directly without navigating to the process', async () => {
    listTemplates.mockResolvedValue([own]);
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('button', { name: 'Запустить' }));
    expect(screen.getByRole('dialog', { name: 'launch my-process run' })).toBeInTheDocument();
    expect(createTemplate).not.toHaveBeenCalled();
  });

  it('copies the complete body under a new name through draft creation only', async () => {
    listTemplates.mockResolvedValue([system]);
    const body = {
      schema_version: 1,
      nodes: [{ id: 'original', type: 'set', values: { nested: [1, { keep: true }] } }],
      edges: [],
      start: 'original',
      launch_form: { kind: 'inline', schema: { title: 'Исходная форма', properties: {} } },
    };
    getTemplate.mockResolvedValue({ name: system.name, body, published: true, revision: 2 });
    createTemplate.mockResolvedValue({
      ...own,
      name: 'my-copy',
      revision: 1,
      published: false,
    });
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('button', { name: 'Копировать' }));
    expect(getTemplate).not.toHaveBeenCalled();
    await userEvent.type(screen.getByLabelText('Имя (латиницей, через дефис)'), 'my-copy');
    await userEvent.click(screen.getByRole('button', { name: 'Создать черновик' }));
    expect(getTemplate).toHaveBeenCalledExactlyOnceWith(system.name);
    expect(createTemplate).toHaveBeenCalledExactlyOnceWith({ name: 'my-copy', body });
  });

  it('filters the library by the category column facet', async () => {
    const lifecycleProcess = {
      ...system,
      name: 'onboarding-test',
      display_title: 'Приём в компанию',
      category: 'lifecycle',
    };
    const accessProcess = {
      ...system,
      name: 'grant-test',
      display_title: 'Выдача прав',
      category: 'access',
    };
    listTemplates.mockResolvedValue([lifecycleProcess, accessProcess]);
    renderRoutePage(RouteModule);
    await screen.findByRole('link', { name: 'Приём в компанию' });

    const libraryTable = screen.getByRole('group', { name: 'Системные процессы' });
    await userEvent.click(within(libraryTable).getByRole('button', { name: 'Фильтр: Категория' }));
    await userEvent.click(screen.getByRole('checkbox', { name: 'Доступы и права' }));
    await userEvent.click(screen.getByRole('button', { name: 'Применить' }));

    expect(screen.getByRole('link', { name: 'Выдача прав' })).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Приём в компанию' })).not.toBeInTheDocument();
  });

  it('filters both collections by the global search and switches to template library', async () => {
    const lifecycleProcess = {
      ...system,
      name: 'onboarding-test',
      display_title: 'Приём в компанию',
      category: 'lifecycle',
    };
    const accessProcess = {
      ...system,
      name: 'grant-test',
      display_title: 'Выдача прав',
      category: 'access',
    };
    listTemplates.mockResolvedValue([lifecycleProcess, accessProcess]);

    renderRoutePage(RouteModule);

    expect(await screen.findByRole('link', { name: 'Приём в компанию' })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Выдача прав' })).toBeInTheDocument();

    // The search spans both collections and matches the slug as well as the title.
    await userEvent.type(screen.getByPlaceholderText('Поиск по названию или коду…'), 'grant-test');

    expect(screen.getByRole('link', { name: 'Выдача прав' })).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Приём в компанию' })).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: 'Библиотека шаблонов' }));

    expect(await screen.findByRole('heading', { name: 'Библиотека шаблонов' })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Выдача прав' })).toBeInTheDocument();
  });

  it('does not offer launch without runs.start or run a draft', async () => {
    listTemplates.mockResolvedValue([own]);
    can.mockImplementation((permission?: string) => permission !== 'runs.start');
    renderRoutePage(RouteModule);
    await screen.findByRole('link', { name: 'Мой процесс' });
    expect(screen.queryByRole('button', { name: 'Запустить' })).not.toBeInTheDocument();
    expect(getTemplate).not.toHaveBeenCalled();
    expect(createTemplate).not.toHaveBeenCalled();
  });

  it('does not create a partial copy when loading the original fails', async () => {
    listTemplates.mockResolvedValue([system]);
    getTemplate.mockRejectedValue(new Error('original unavailable'));
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('button', { name: 'Копировать' }));
    await userEvent.type(screen.getByLabelText('Имя (латиницей, через дефис)'), 'my-copy');
    await userEvent.click(screen.getByRole('button', { name: 'Создать черновик' }));
    expect(getTemplate).toHaveBeenCalledExactlyOnceWith(system.name);
    expect(createTemplate).not.toHaveBeenCalled();
  });

  it('disables direct launch for drafts', async () => {
    listTemplates.mockResolvedValue([{ ...own, published: false }]);
    renderRoutePage(RouteModule);
    expect(await screen.findByRole('button', { name: 'Запустить' })).toBeDisabled();
  });

  it('preserves the publishing permission gate without fetching or exposing operations', () => {
    can.mockReturnValue(false);
    renderRoutePage(RouteModule);
    expect(listTemplates).not.toHaveBeenCalled();
    expect(
      screen.queryByRole('button', { name: /Новый процесс|Копировать|Запустить/ }),
    ).not.toBeInTheDocument();
    expect(getTemplate).not.toHaveBeenCalled();
    expect(createTemplate).not.toHaveBeenCalled();
  });
});

describe('process name validation', () => {
  it('describes the slug rule in one place', async () => {
    const { processNameProblem } = await import('./processes');
    expect(processNameProblem('contractor-access')).toBeUndefined();
    expect(processNameProblem('team-2026')).toBeUndefined();
    expect(processNameProblem('плохое имя !!')).toBe('format');
    expect(processNameProblem('Bad Name')).toBe('format');
    expect(processNameProblem('-leading')).toBe('format');
    expect(processNameProblem('trailing-')).toBe('format');
    expect(processNameProblem('double--hyphen')).toBe('format');
    expect(processNameProblem('a'.repeat(81))).toBe('length');
  });

  it('refuses a non-slug name in the create dialog instead of creating a template', async () => {
    renderRoutePage(RouteModule);

    await userEvent.click(await screen.findByRole('button', { name: 'Новый процесс' }));
    const input = screen.getByLabelText('Имя (латиницей, через дефис)');
    await userEvent.type(input, 'плохое имя !!');

    expect(screen.getByRole('alert')).toHaveTextContent(
      'Имя: латиница, цифры и дефисы между ними.',
    );

    const submit = screen.getByRole('button', { name: 'Создать черновик' });
    expect(submit).toBeDisabled();
    fireEvent.click(submit);
    expect(createTemplate).not.toHaveBeenCalled();
  });

  it('creates a draft for a valid slug', async () => {
    createTemplate.mockResolvedValue({
      name: 'contractor-access',
      revision: 1,
      published: false,
      updated_at: '2026-01-01T00:00:00Z',
    });
    renderRoutePage(RouteModule);

    await userEvent.click(await screen.findByRole('button', { name: 'Новый процесс' }));
    const input = screen.getByLabelText('Имя (латиницей, через дефис)');
    await userEvent.type(input, 'contractor-access');
    await userEvent.click(screen.getByRole('button', { name: 'Создать черновик' }));

    expect(createTemplate).toHaveBeenCalledTimes(1);
    const call = createTemplate.mock.calls[0]?.[0] as { name: string; body: ProcessBody };
    expect(call.name).toBe('contractor-access');
    expect(call.body.schema_version).toBe(1);
    expect(call.body.nodes).toEqual([
      { id: 'start', name: 'Начальные значения', type: 'set', values: { note: 'начало' } },
    ]);
    expect(call.body.edges).toEqual([]);
    expect(call.body.launch_form).toMatchObject({ kind: 'inline', schema: { properties: {} } });
  });
});

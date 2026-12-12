import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { PersonSummary } from '@/api';
import * as RouteModule from './people';

const { listPeople, listPersonRequests, navigate, SOURCE_ID, search } = vi.hoisted(() => {
  const search: Record<string, unknown> = {};
  return {
    listPeople: vi.fn(),
    listPersonRequests: vi.fn(),
    navigate: vi.fn(),
    SOURCE_ID: '304c7247-1bfb-49bb-a371-12d92638be07',
    search,
  };
});

const SOURCE = {
  id: SOURCE_ID,
  name: 'e2e.people.secondary',
  kind: 'ad',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
};

const PERSON: PersonSummary = {
  id: '11111111-1111-4111-8111-111111111111',
  display_name: 'E2E Person 25',
  primary_source_id: 'ce13c9d1-839b-416b-83aa-60fab2f3b8aa',
  primary_source_name: 'e2e.people.primary',
  created_at: '2026-09-29T00:00:00Z',
  retired_at: null,
};

vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/people', search }),
  useNavigate: () => navigate,
}));

vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    getMe: vi.fn(),
    listPeople,
    listPersonRequests,
    listSources: vi.fn().mockResolvedValue([
      {
        id: SOURCE_ID,
        name: 'e2e.people.secondary',
        kind: 'ad',
        config: {},
        can_create_person: false,
        requires_person_approval: false,
        sync_requested_at: null,
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    ]),
  }),
);

vi.mock('@/components/urm/app-shell', () => appShellMock);

vi.mock('@/hooks/use-session', () => import('@/test/test-doubles').then((m) => m.sessionModule));

beforeEach(() => {
  vi.clearAllMocks();
  delete search.q;
  delete search.status;
  delete search.filters;
  delete search.page;
  delete search.view;
  search.source = SOURCE_ID;
  localStorage.setItem('urm.language', 'ru');
  listPeople.mockResolvedValue({ items: [PERSON], total: 1, limit: 25, offset: 0 });
  listPersonRequests.mockResolvedValue({ items: [], total: 0, limit: 25, offset: 0 });
});

describe('people list with a source filter', () => {
  it('shows one reset for column-only filters', async () => {
    delete search.source;
    search.filters = '{"name":{"text":"anna"}}';
    renderRoutePage(RouteModule);
    expect(await screen.findAllByRole('button', { name: 'Сбросить фильтры' })).toHaveLength(1);
  });

  it('clears global and column filters independently', async () => {
    search.q = 'anna';
    search.status = 'active';
    search.filters = '{"name":{"text":"anna"}}';
    search.page = 2;
    renderRoutePage(RouteModule);
    await screen.findByRole('button', { name: 'Сбросить фильтры' });
    await userEvent.click(screen.getByRole('button', { name: 'Сбросить фильтр: Статус' }));
    expect(navigate).toHaveBeenCalledWith({
      search: { ...search, status: undefined, page: undefined },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Сбросить фильтры' }));
    expect(navigate).toHaveBeenCalledWith({
      search: { ...search, filters: undefined, page: undefined },
    });
  });

  it('does not fetch the directory for request-only filters', async () => {
    search.view = 'requests';
    search.filters = '{"status":{"values":["pending_approval"]}}';
    renderRoutePage(RouteModule);
    await screen.findByText('Заявок нет');
    expect(listPersonRequests).toHaveBeenCalledWith(
      expect.objectContaining({ filters: search.filters }),
    );
    expect(listPeople).not.toHaveBeenCalled();
  });

  it('asks the API by source id and explains whom the filter shows', async () => {
    renderRoutePage(RouteModule);

    expect(
      await screen.findByText('Показаны люди с учётной записью в источнике «e2e.people.secondary»'),
    ).toBeInTheDocument();
    expect(listPeople).toHaveBeenCalledWith(
      expect.objectContaining({ source_id: SOURCE.id, limit: 25, offset: 0 }),
    );
  });

  it('keeps identity first and both active and retired states readable', async () => {
    listPeople.mockResolvedValue({
      items: [
        PERSON,
        {
          ...PERSON,
          id: 'retired-person',
          display_name: 'Retired Person',
          retired_at: '2026-10-01T00:00:00Z',
        },
      ],
      total: 2,
    });
    renderRoutePage(RouteModule);
    const person = await screen.findByRole('link', { name: /E2E Person 25/ });
    expect(person).toHaveTextContent('E2E Person 25');
    const row = person.closest('tr');
    expect(row).toHaveTextContent('e2e.people.primary');
    expect(row).toHaveTextContent('активен');
    expect(screen.getByRole('link', { name: /Retired Person/ }).closest('tr')).toHaveTextContent(
      'уволен',
    );
  });

  it('preserves focus on the search input while typing and querying', async () => {
    renderRoutePage(RouteModule);
    const searchInput = await screen.findByRole('textbox', { name: 'Поиск по людям' });
    searchInput.focus();
    expect(searchInput).toHaveFocus();
    await userEvent.type(searchInput, 'admin');
    expect(searchInput).toHaveFocus();
    expect(searchInput).toHaveValue('admin');
  });

  it('renders active filter chip for source and allows clearing search input', async () => {
    renderRoutePage(RouteModule);
    expect(
      await screen.findByRole('button', { name: 'Сбросить фильтр: Источник' }),
    ).toBeInTheDocument();

    const searchInput = await screen.findByRole('textbox', { name: 'Поиск по людям' });
    await userEvent.type(searchInput, 'test');
    expect(searchInput).toHaveValue('test');

    const clearBtn = screen.getByRole('button', { name: 'Очистить поиск' });
    expect(clearBtn).toBeInTheDocument();
    await userEvent.click(clearBtn);
    expect(searchInput).toHaveValue('');
  });
});

import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import * as RouteModule from './processes.catalog.forms';

const { listForms, createForm, navigate } = vi.hoisted(() => ({
  listForms: vi.fn(),
  createForm: vi.fn(),
  navigate: vi.fn(),
}));

vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/processes/catalog/forms', search: {} }),
  useNavigate: () => navigate,
}));

vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    listForms,
    createForm,
  }),
);

vi.mock('@/components/urm/app-shell', () => appShellMock);

function summary(overrides: Record<string, unknown> = {}) {
  return {
    id: 'f1',
    name: 'onboarding',
    title: 'Онбординг',
    revision: 2,
    published: true,
    updated_at: '2026-01-01T00:00:00Z',
    ...overrides,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  listForms.mockResolvedValue({ items: [], total: 0 });
});

describe('forms catalog', () => {
  it('lists a form with title, technical name and published state', async () => {
    listForms.mockResolvedValue({ items: [summary()], total: 1 });
    renderRoutePage(RouteModule);

    expect(await screen.findByText('Онбординг')).toBeInTheDocument();
    expect(screen.getByText('onboarding')).toBeInTheDocument();
    expect(screen.getByText('опубликована')).toBeInTheDocument();
  });

  it('shows the empty state together with the initial scope note', async () => {
    renderRoutePage(RouteModule);

    expect(await screen.findByText('Форм нет')).toBeInTheDocument();
    expect(screen.getByText(/Библиотека для переиспользования/)).toBeInTheDocument();
  });

  it('creates an empty form from a slug and a title', async () => {
    createForm.mockResolvedValue(summary({ published: false }));
    renderRoutePage(RouteModule);

    await userEvent.click(await screen.findByRole('button', { name: 'Новая форма' }));
    await userEvent.type(
      screen.getByLabelText('Техническое имя (латиницей, через дефис)'),
      'onboarding',
    );
    await userEvent.type(screen.getByLabelText('Название'), 'Онбординг');
    await userEvent.click(screen.getByRole('button', { name: 'Создать форму' }));

    await waitFor(() => {
      expect(createForm).toHaveBeenCalledTimes(1);
    });
    expect(createForm).toHaveBeenCalledWith({
      name: 'onboarding',
      schema: {
        type: 'object',
        title: 'Онбординг',
        properties: {},
        required: [],
        additionalProperties: false,
      },
    });
  });

  it('refuses a non-slug technical name', async () => {
    renderRoutePage(RouteModule);

    await userEvent.click(await screen.findByRole('button', { name: 'Новая форма' }));
    await userEvent.type(
      screen.getByLabelText('Техническое имя (латиницей, через дефис)'),
      'Плохое имя',
    );
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Имя: латиница, цифры и дефисы между ними.',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Создать форму' }));
    expect(createForm).not.toHaveBeenCalled();
  });

  it('paginates the catalog at the shared page size', async () => {
    listForms.mockResolvedValue({
      items: Array.from({ length: 25 }, (_, index) =>
        summary({
          id: `f${String(index)}`,
          name: `form-${String(index)}`,
          title: `Форма ${String(index)}`,
          revision: 1,
        }),
      ),
      total: 40,
    });
    renderRoutePage(RouteModule);

    await screen.findByText('Форма 0');
    await userEvent.click(screen.getByRole('button', { name: 'Вперёд' }));

    expect(navigate).toHaveBeenCalledWith(expect.objectContaining({ search: { page: 2 } }));
  });
});

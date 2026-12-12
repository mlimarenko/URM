import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import * as RouteModule from './runs';

const { navigate } = vi.hoisted(() => ({ navigate: vi.fn() }));
vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/runs', search: {} }),
  useNavigate: () => navigate,
}));
vi.mock('@/components/urm/app-shell', () => appShellMock);
vi.mock('@/hooks/use-session', () => import('@/test/test-doubles').then((m) => m.sessionModule));
vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    listRuns: vi.fn().mockResolvedValue({
      items: [
        {
          id: 'run-one',
          template_name: 'Join the team',
          template_revision: 3,
          workflow_type: 'onboarding',
          source_name: 'Directory',
          status: 'failed',
          started_at: '2026-10-07T09:00:00Z',
          finished_at: '2026-10-07T09:00:17Z',
          is_dry_run: true,
          schedule_id: 'schedule-one',
        },
      ],
      total: 1,
    }),
  }),
);

describe('run list scan order', () => {
  beforeEach(() => {
    navigate.mockClear();
    localStorage.setItem('urm.language', 'ru');
  });

  it('explains name and seconds filters while selecting workflow types by their visible labels', async () => {
    const user = userEvent.setup();
    renderRoutePage(RouteModule);
    await user.click(await screen.findByRole('button', { name: 'Фильтр: Процесс' }));
    expect(
      screen.getByText('Название процесса или источник. Тип процесса выбирается над таблицей.'),
    ).toBeVisible();
    await user.keyboard('{Escape}');
    await user.click(screen.getByRole('combobox', { name: 'Все типы' }));
    await user.click(await screen.findByRole('option', { name: 'Синхронизация источника' }));
    expect(navigate).toHaveBeenCalledWith({
      search: { type: 'urm.sync-source', page: undefined },
    });
    await user.click(screen.getByRole('button', { name: 'Фильтр: Длительность' }));
    expect(screen.getByText('Значения в секундах')).toBeVisible();
  });

  it('starts with process identity and keeps status, execution mode and timing visible', async () => {
    renderRoutePage(RouteModule);
    const link = await screen.findByRole('link', { name: /Join the team/ });
    const row = link.closest('tr');
    expect(row).not.toBeNull();
    const cells = within(row as HTMLElement);
    expect(link).toHaveTextContent('Join the team');
    expect(link).toHaveTextContent('Directory');
    expect(cells.getByText('сбой')).toBeVisible();
    expect(cells.getByText('пробный')).toBeVisible();
    expect(cells.getByText('по расписанию')).toBeVisible();
    expect(row).toHaveTextContent('17');
    expect(screen.getByRole('combobox', { name: 'Все типы' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'отменён' })).toBeVisible();
    expect(screen.getByRole('navigation', { name: 'Страницы списка' })).toBeVisible();
  });

  it('keeps process identity and status out of the column chooser', async () => {
    const user = userEvent.setup();
    renderRoutePage(RouteModule);
    await screen.findByRole('link', { name: /Join the team/ });
    await user.click(screen.getByRole('button', { name: 'Колонки' }));
    expect(await screen.findByRole('menuitemcheckbox', { name: 'Процесс' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(screen.getByRole('menuitemcheckbox', { name: 'Статус' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(screen.getByRole('menuitemcheckbox', { name: 'Время' })).not.toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });
});

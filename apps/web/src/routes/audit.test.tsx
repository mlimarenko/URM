import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { toasts } from '@/test/test-doubles';
import { api, ApiError } from '@/api';
import * as RouteModule from './audit';

const { navigate, search } = vi.hoisted(() => {
  const search: Record<string, unknown> = { action: 'auth.login', actor: 'reader' };
  return { navigate: vi.fn(), search };
});
vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/audit', search }),
  useNavigate: () => navigate,
}));
vi.mock('@/components/urm/app-shell', () => appShellMock);
vi.mock('@/hooks/use-session', () => import('@/test/test-doubles').then((m) => m.sessionModule));
vi.mock('sonner', async () => (await import('@/test/test-doubles')).sonner);
vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    listAuditEvents: vi.fn().mockResolvedValue({ items: [], total: 0 }),
    exportAudit: vi.fn(),
  }),
);

const createUrl = vi.fn<typeof URL.createObjectURL>();
const revokeUrl = vi.fn<typeof URL.revokeObjectURL>();

describe('audit export menu', () => {
  beforeEach(() => {
    delete search.filters;
    delete search.page;
    delete search.pageSize;
    navigate.mockClear();
    vi.mocked(api.exportAudit).mockReset();
    toasts.error.mockClear();
    createUrl.mockReset().mockReturnValue('blob:audit-export');
    revokeUrl.mockReset();
    vi.spyOn(URL, 'createObjectURL').mockImplementation(createUrl);
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(revokeUrl);
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => undefined);
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('keeps sign-in evidence and actor identifiers behind the row disclosure', async () => {
    const subject = 'f2aca9a8-223d-4d0f-902d-cafa3389dfad';
    const target = `${subject}:revision=12:group_count=21:outcome=granted`;
    vi.mocked(api.listAuditEvents).mockResolvedValueOnce({
      items: [
        {
          id: 'event-one',
          action: 'auth.evidence',
          target,
          actor: { subject, display_name: 'Reader' },
          occurred_at: '2026-12-28T08:38:00Z',
        },
      ],
      total: 1,
    });
    renderRoutePage(RouteModule);
    expect(await screen.findByText('Вход разрешён · Групп: 21')).toBeVisible();
    expect(screen.queryByText(target)).toBeNull();
    expect(screen.queryByText('auth.evidence')).toBeNull();
    await userEvent.click(
      screen.getByRole('button', { name: /Подробности: Проверка прав при входе/ }),
    );
    expect(screen.getByText(target)).toBeVisible();
    expect(screen.getByText('auth.evidence')).toBeVisible();
  });

  it('filters event by canonical action while retaining the legacy constraint', async () => {
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('button', { name: 'Фильтр: Событие' }));
    await userEvent.click(screen.getByRole('checkbox', { name: 'Вход в URM' }));
    await userEvent.click(screen.getByRole('button', { name: 'Применить' }));
    expect(navigate).toHaveBeenCalledWith({
      search: {
        action: 'auth.login',
        actor: 'reader',
        filters: '{"event":{"values":["auth.login"]}}',
        page: undefined,
      },
    });
  });

  it('allows clearing a legacy action without clearing the actor', async () => {
    renderRoutePage(RouteModule);
    await userEvent.click(screen.getByRole('button', { name: 'Сбросить фильтр: Событие' }));
    expect(navigate).toHaveBeenCalledWith({
      search: { action: undefined, actor: 'reader', page: undefined },
    });
  });

  it.each([
    { format: 'csv', filters: undefined },
    { format: 'json', filters: undefined },
    { format: 'csv', filters: '{"object":{"text":"directory"}}' },
    { format: 'json', filters: '{"object":{"text":"directory"}}' },
  ] as const)(
    'keeps keyboard focus and prevents duplicate $format exports while pending (filters: $filters)',
    async ({ format, filters }) => {
      search.filters = filters;
      search.page = 3;
      search.pageSize = 25;
      const user = userEvent.setup();
      const blob = new Blob(['audit']);
      let finish: () => void = () => {
        throw new Error('Export was not started');
      };
      vi.mocked(api.exportAudit).mockImplementation(
        () =>
          new Promise<Blob>((resolve) => {
            finish = () => {
              resolve(blob);
            };
          }),
      );
      renderRoutePage(RouteModule);
      const trigger = screen.getByRole('button', { name: 'Экспорт' });
      trigger.focus();
      await user.keyboard('{Enter}');
      await user.click(await screen.findByRole('menuitem', { name: format.toUpperCase() }));
      expect(api.exportAudit).toHaveBeenCalledExactlyOnceWith({
        format,
        action: 'auth.login',
        actor: 'reader',
        ...(filters ? { filters } : {}),
      });
      await waitFor(() => {
        expect(trigger).toHaveFocus();
      });
      expect(trigger).toBeEnabled();
      expect(trigger).toHaveAttribute('aria-busy', 'true');
      await user.keyboard('{Enter}');
      for (const item of await screen.findAllByRole('menuitem')) {
        expect(item).toHaveAttribute('aria-disabled', 'true');
        await user.click(item);
      }
      expect(api.exportAudit).toHaveBeenCalledTimes(1);
      await user.keyboard('{Escape}');
      act(() => {
        finish();
      });
      await waitFor(() => {
        expect(trigger).toHaveAttribute('aria-busy', 'false');
      });
      expect(trigger).toHaveFocus();
      expect(createUrl).toHaveBeenCalledWith(blob);
      expect(revokeUrl).toHaveBeenCalledWith('blob:audit-export');
    },
  );

  it('keeps focus and allows another export after a failed request', async () => {
    vi.mocked(api.exportAudit).mockRejectedValue(new ApiError(503, 'Service unavailable'));
    const user = userEvent.setup();
    renderRoutePage(RouteModule);
    const trigger = screen.getByRole('button', { name: 'Экспорт' });
    await user.click(trigger);
    await user.click(await screen.findByRole('menuitem', { name: 'CSV' }));
    await waitFor(() => {
      expect(toasts.error).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(trigger).toHaveFocus();
    });
    expect(trigger).toHaveAttribute('aria-busy', 'false');
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('menuitem', { name: 'CSV' })).not.toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(createUrl).not.toHaveBeenCalled();
  });
});

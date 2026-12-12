import { createApiMock } from '@/test/mocks';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import { NotificationInbox } from './notification-inbox';
import type { NotificationItem } from '@/api';

const { listNotifications, markNotificationRead } = vi.hoisted(() => ({
  listNotifications: vi.fn(),
  markNotificationRead: vi.fn(),
}));
vi.mock('@/api', (original) =>
  createApiMock(original, { listNotifications, markNotificationRead }),
);
const item: NotificationItem = {
  id: 'f3728269-1246-417e-be66-6956e9aabf55',
  run_id: '63cc9b14-bb65-44a3-8748-78fcb6c516a4',
  rule_id: 'done',
  event: 'run.succeeded',
  subject: 'Процесс закончен',
  body: '<strong>обычный текст</strong>',
  created_at: '2026-10-04T12:00:00Z',
  read_at: null,
};
function renderInbox(allowed = true) {
  return renderWithProviders(
    <SessionContext.Provider
      value={{
        me: null,
        query: {} as SessionValue['query'],
        can: (permission) => allowed && permission === 'notifications.read',
      }}
    >
      <NotificationInbox />
    </SessionContext.Provider>,
    { withSession: false },
  );
}
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  listNotifications.mockResolvedValue({ items: [item], total: 1, unread_count: 1 });
  markNotificationRead.mockResolvedValue({ ...item, read_at: '2026-10-04T13:00:00Z' });
});
describe('own notification inbox', () => {
  it('renders literal text and marks only the selected notification as read after success', async () => {
    renderInbox();
    expect(await screen.findByRole('heading', { name: item.subject })).toBeInTheDocument();
    expect(screen.getByText(item.body)).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Открыть запуск' })).not.toBeInTheDocument();
    listNotifications.mockResolvedValue({
      items: [{ ...item, read_at: '2026-10-04T13:00:00Z' }],
      total: 1,
      unread_count: 0,
    });
    await userEvent.click(screen.getByRole('button', { name: 'Отметить прочитанным' }));
    await waitFor(() => {
      expect(markNotificationRead).toHaveBeenCalledWith(item.id);
    });
    expect(await screen.findByText('Прочитано')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Отметить прочитанным' })).not.toBeInTheDocument();
  });
  it('does not fetch any inbox without its permission', () => {
    renderInbox(false);
    expect(screen.getByText('Недостаточно прав')).toBeInTheDocument();
    expect(listNotifications).not.toHaveBeenCalled();
  });
  it('keeps an unread message after mark-read failure and does not display raw backend errors', async () => {
    markNotificationRead.mockRejectedValue(new Error('private database detail'));
    renderInbox();
    await userEvent.click(await screen.findByRole('button', { name: 'Отметить прочитанным' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Не удалось отметить сообщение');
    expect(screen.getByText('Не прочитано')).toBeInTheDocument();
    expect(screen.queryByText('private database detail')).not.toBeInTheDocument();
  });
  it('resets pagination when the unread filter changes and distinguishes the empty states', async () => {
    listNotifications.mockResolvedValue({ items: [item], total: 21, unread_count: 1 });
    renderInbox();
    await userEvent.click(await screen.findByRole('button', { name: 'Вперёд' }));
    await waitFor(() => {
      expect(listNotifications).toHaveBeenCalledWith({ unread_only: false, limit: 20, offset: 20 });
    });
    listNotifications.mockResolvedValue({ items: [], total: 0, unread_count: 0 });
    await userEvent.click(screen.getByRole('checkbox', { name: 'Только непрочитанные' }));
    expect(await screen.findByText('Все уведомления прочитаны')).toBeInTheDocument();
    expect(listNotifications).toHaveBeenLastCalledWith({ unread_only: true, limit: 20, offset: 0 });
  });
});

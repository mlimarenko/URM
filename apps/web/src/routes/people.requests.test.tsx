import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createRouterMock } from '@/test/mocks';
import { renderPeople } from '@/test/people-render';
import { PENDING_REQUEST, meWith } from '@/test/people-fixtures';
import { toasts } from '@/test/test-doubles';

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).apiMockFor('people-requests')(importOriginal),
);

vi.mock('sonner', async () => (await import('@/test/test-doubles')).sonner);

vi.mock('@tanstack/react-router', () => createRouterMock({ pathname: '/people' }));

import { api } from '@/api';
import { PersonRequests } from './people';

function renderRequests(onNavigate: (next: unknown) => void = vi.fn(), state?: 'pending_approval') {
  return renderPeople(<PersonRequests state={state} page={1} onNavigate={onNavigate} />);
}

describe('requests view', () => {
  beforeEach(() => {
    localStorage.setItem('urm.language', 'ru');
    toasts.error.mockClear();
    toasts.success.mockClear();
    vi.mocked(api.getMe).mockResolvedValue(
      meWith(['people.read', 'people.create', 'people.approve']),
    );
    vi.mocked(api.listPersonRequests).mockResolvedValue({
      items: [PENDING_REQUEST],
      total: 1,
      limit: 25,
      offset: 0,
    });
    vi.mocked(api.approvePersonRequest).mockResolvedValue({
      ...PENDING_REQUEST,
      state: 'approved',
    });
    vi.mocked(api.rejectPersonRequest).mockResolvedValue({
      ...PENDING_REQUEST,
      state: 'rejected',
      reason: 'дубликат',
    });
  });

  it('renders the requests returned by the API', async () => {
    renderRequests();
    expect(await screen.findByText('Петров Иван')).toBeInTheDocument();
    expect(screen.getByRole('cell', { name: 'i.petrov' })).toBeInTheDocument();
    expect(screen.getByRole('cell', { name: 'ad-head' })).toBeInTheDocument();
    expect(screen.getByText('Ждёт согласования')).toBeInTheDocument();
  });

  it('writes the chosen state into the URL through onNavigate', async () => {
    const onNavigate = vi.fn();
    renderRequests(onNavigate);
    await userEvent.click(await screen.findByRole('button', { name: 'Фильтр: Статус' }));
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Отклонена' }));
    await userEvent.click(screen.getByRole('button', { name: 'Применить' }));
    expect(onNavigate).toHaveBeenCalledWith({
      filters: '{"status":{"values":["rejected"]}}',
      page: undefined,
    });
  });

  it('filters request source by displayed name without source-management access', async () => {
    const onNavigate = vi.fn();
    renderRequests(onNavigate);
    await userEvent.click(await screen.findByRole('button', { name: 'Фильтр: Источник' }));
    await userEvent.type(screen.getByRole('textbox', { name: 'Источник' }), 'ad-head');
    await userEvent.click(screen.getByRole('button', { name: 'Применить' }));
    expect(onNavigate).toHaveBeenCalledWith({
      filters: '{"source":{"text":"ad-head"}}',
      page: undefined,
    });
  });

  it('approves through the API and refetches the list', async () => {
    renderRequests();
    await userEvent.click(await screen.findByRole('button', { name: 'Одобрить' }));
    await waitFor(() => {
      expect(api.approvePersonRequest).toHaveBeenCalledWith('req-pending', undefined);
    });
    await waitFor(() => {
      expect(vi.mocked(api.listPersonRequests).mock.calls.length).toBeGreaterThan(1);
    });
  });

  it('opens a reject dialog whose confirm stays disabled until a reason is typed', async () => {
    renderRequests();
    await userEvent.click(await screen.findByRole('button', { name: 'Отклонить' }));
    const confirm = await screen.findByRole('button', { name: 'Отклонить' });
    expect(confirm).toBeDisabled();
    await userEvent.type(screen.getByRole('textbox'), 'дубликат');
    expect(confirm).toBeEnabled();
    await userEvent.click(confirm);
    await waitFor(() => {
      expect(api.rejectPersonRequest).toHaveBeenCalledWith('req-pending', 'дубликат');
    });
  });

  it('hides both decision buttons without people.approve', async () => {
    vi.mocked(api.getMe).mockResolvedValue(meWith(['people.read', 'people.create']));
    renderRequests();
    await screen.findByText('Петров Иван');
    expect(screen.queryByRole('button', { name: 'Одобрить' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Отклонить' })).toBeNull();
  });
});

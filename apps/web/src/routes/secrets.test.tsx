import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor, fireEvent } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ApiError } from '@/api';
import { renderWithProviders } from '@/test/render';
import { toasts } from '@/test/test-doubles';

vi.mock('sonner', async () => (await import('@/test/test-doubles')).sonner);

vi.mock('@/components/urm/app-shell', () => ({
  AppShell: ({ children, actions }: Readonly<{ children: ReactNode; actions?: ReactNode }>) => (
    <div>
      {actions}
      {children}
    </div>
  ),
}));

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).apiMockFor('secrets')(importOriginal),
);

vi.mock('@/hooks/use-session', () => import('@/test/test-doubles').then((m) => m.sessionModule));

import { api } from '@/api';
import { SecretsPage } from './secrets';

function renderPage() {
  return renderWithProviders(<SecretsPage />);
}

async function openCreateDialog() {
  await userEvent.click(await screen.findByRole('button', { name: 'Добавить секрет' }));
}

describe('secrets page', () => {
  beforeEach(() => {
    toasts.error.mockClear();
    toasts.success.mockClear();
    vi.mocked(api.listSecrets).mockResolvedValue([]);
  });

  it('explains the required write-only value once the field is touched', async () => {
    renderPage();
    await openCreateDialog();
    const value = screen.getByLabelText('Значение');
    expect(screen.getByLabelText('Имя')).toHaveAccessibleDescription(
      /вы выберете в настройках источника или процесса/,
    );
    expect(screen.queryByText(/Значение обязательно/)).toBeNull();
    await userEvent.type(value, 'x');
    await userEvent.clear(value);
    expect(await screen.findByText(/Значение обязательно/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Сохранить' })).toBeDisabled();
    await userEvent.keyboard('{Escape}');
  });

  it('keeps deletion in a row menu and still requires confirmation', async () => {
    vi.mocked(api.listSecrets).mockResolvedValue([
      { name: 'ad-bind', created_at: '2026-01-01T00:00:00Z', key_version: 1 },
    ]);
    renderPage();
    await screen.findByText('ad-bind');
    expect(screen.queryByRole('button', { name: 'Удалить' })).toBeNull();
    expect(screen.queryByText('значение скрыто')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Действия: ad-bind' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Удалить' }));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Удалить секрет' })).toBeDisabled();
    expect(api.deleteSecret).not.toHaveBeenCalled();
    await userEvent.keyboard('{Escape}');
  });

  it('filters secrets by an inclusive creation-date range', async () => {
    vi.mocked(api.listSecrets).mockResolvedValue([
      { name: 'older-secret', created_at: '2026-01-05T09:00:00Z', key_version: 1 },
      { name: 'newer-secret', created_at: '2026-03-05T09:00:00Z', key_version: 1 },
    ]);
    renderPage();
    await screen.findByText('older-secret');

    await userEvent.click(screen.getByRole('button', { name: 'Фильтр: Время' }));
    fireEvent.change(screen.getByLabelText('От'), { target: { value: '2026-02-01' } });
    await userEvent.click(screen.getByRole('button', { name: 'Применить' }));

    expect(await screen.findByText('newer-secret')).toBeVisible();
    expect(screen.queryByText('older-secret')).toBeNull();
    expect(screen.getByRole('button', { name: 'Действия: newer-secret' })).toBeVisible();
  });

  it('localizes a duplicate secret name instead of the server text', async () => {
    vi.mocked(api.createSecret).mockRejectedValue(
      new ApiError(409, 'a secret with this name already exists'),
    );
    renderPage();
    await openCreateDialog();
    await userEvent.type(screen.getByLabelText('Имя'), 'ad-bind');
    await userEvent.type(screen.getByLabelText('Значение'), 'secret-value');
    await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
    await waitFor(() => {
      expect(toasts.error).toHaveBeenCalledWith('Секрет с таким именем уже существует.');
    });
    expect(toasts.error).not.toHaveBeenCalledWith('a secret with this name already exists');
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.getByRole('button', { name: 'Добавить секрет' })).toHaveFocus();
  });
});

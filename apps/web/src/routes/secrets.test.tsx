import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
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

const first = { name: 'ad-bind', created_at: '2026-01-01T00:00:00Z', key_version: 1 };
const second = { ...first, name: 'mail-bind' };

async function fillCreateDialog() {
  await openCreateDialog();
  await userEvent.type(screen.getByLabelText('Имя'), first.name);
  await userEvent.type(screen.getByLabelText('Значение'), 'x');
  return screen.getByRole('button', { name: 'Сохранить' });
}

async function openDeleteDialog(name: string) {
  await userEvent.click(await screen.findByRole('button', { name: `Действия: ${name}` }));
  await userEvent.click(await screen.findByRole('menuitem', { name: 'Удалить' }));
  return within(await screen.findByRole('dialog'));
}

async function confirmDelete() {
  const dialog = within(screen.getByRole('dialog'));
  await userEvent.type(dialog.getByRole('textbox'), 'удалить');
  await userEvent.click(dialog.getByRole('button', { name: 'Удалить секрет' }));
}

describe('secrets page', () => {
  beforeEach(() => {
    toasts.error.mockClear();
    toasts.success.mockClear();
    vi.mocked(api.createSecret).mockReset();
    vi.mocked(api.deleteSecret).mockReset();
    vi.mocked(api.listSecrets).mockReset().mockResolvedValue([]);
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

  it('keeps a single localized conflict with the name and preserves the value for retry', async () => {
    vi.mocked(api.createSecret)
      .mockRejectedValueOnce(new ApiError(409, 'a secret with this name already exists'))
      .mockResolvedValueOnce(second);
    renderPage();
    const save = await fillCreateDialog();
    await userEvent.click(save);
    const dialog = within(screen.getByRole('dialog'));
    const alert = await dialog.findByRole('alert');
    expect(alert).toHaveTextContent('Секрет с таким именем уже существует. Выберите другое имя.');
    expect(toasts.error).not.toHaveBeenCalled();
    expect(dialog.queryByText(/a secret with this name already exists/)).toBeNull();
    const name = dialog.getByLabelText('Имя');
    expect(name).toHaveValue(first.name);
    expect(name).toBeInvalid();
    expect(name).toHaveAccessibleDescription(/вы выберете.*Выберите другое имя/);
    const value = dialog.getByLabelText('Значение');
    expect(value).toHaveValue('x');
    await userEvent.type(value, 'y');
    expect(alert).toBeVisible();
    await userEvent.clear(name);
    expect(dialog.queryByRole('alert')).toBeNull();
    expect(name).toBeValid();
    await userEvent.type(name, second.name);
    expect(value).toHaveValue('xy');
    await userEvent.click(save);
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(toasts.success).toHaveBeenCalledTimes(1);
    expect(api.listSecrets).toHaveBeenCalledTimes(2);
  });

  it('keeps a general failure in the dialog and discards the draft on Escape', async () => {
    vi.mocked(api.createSecret).mockRejectedValueOnce(new ApiError(500, 'internal detail'));
    renderPage();
    const save = await fillCreateDialog();
    await userEvent.click(save);
    const dialog = within(screen.getByRole('dialog'));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/сохранение секрета.*обновите список/);
    expect(dialog.queryByText(/internal detail/)).toBeNull();
    expect(dialog.getByLabelText('Имя')).toBeValid();
    expect(dialog.getByLabelText('Значение')).toHaveValue('x');
    expect(save).toBeEnabled();
    expect(toasts.error).not.toHaveBeenCalled();
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.getByRole('button', { name: 'Добавить секрет' })).toHaveFocus();
    await openCreateDialog();
    expect(screen.getByLabelText('Имя')).toHaveValue('');
    expect(screen.getByLabelText('Значение')).toHaveValue('');
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('refreshes after late success without closing the next draft or submitting twice', async () => {
    let finish!: (result: typeof first) => void;
    const pending = new Promise<typeof first>((resolve) => {
      finish = resolve;
    });
    vi.mocked(api.createSecret).mockReturnValueOnce(pending);
    renderPage();
    const save = await fillCreateDialog();
    await userEvent.dblClick(save);
    expect(save).toBeDisabled();
    expect(api.createSecret).toHaveBeenCalledTimes(1);
    await userEvent.keyboard('{Escape}');
    await openCreateDialog();
    await userEvent.type(screen.getByLabelText('Имя'), second.name);
    await act(async () => {
      finish(first);
      await pending;
    });
    await waitFor(() => expect(api.listSecrets).toHaveBeenCalledTimes(2));
    expect(screen.getByLabelText('Имя')).toHaveValue(second.name);
    expect(screen.getByLabelText('Значение')).toHaveValue('');
    expect(toasts.success).not.toHaveBeenCalled();
  });

  it('keeps a refusal with its target and requires fresh confirmation for retry', async () => {
    vi.mocked(api.listSecrets).mockResolvedValue([first, second]);
    vi.mocked(api.deleteSecret)
      .mockRejectedValueOnce(new ApiError(403, 'internal detail'))
      .mockResolvedValueOnce(undefined);
    renderPage();
    const dialog = await openDeleteDialog(first.name);
    await confirmDelete();
    expect(await dialog.findByRole('alert')).toHaveTextContent(/Недостаточно прав.*администратору/);
    expect(dialog.queryByText(/internal detail/)).toBeNull();
    expect(dialog.getByRole('button', { name: 'Удалить секрет' })).toBeDisabled();
    expect(toasts.error).not.toHaveBeenCalled();
    expect(toasts.success).not.toHaveBeenCalled();
    await confirmDelete();
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(api.deleteSecret).toHaveBeenCalledTimes(2);
    expect(api.deleteSecret).toHaveBeenLastCalledWith(first.name);
    expect(toasts.success).toHaveBeenCalledTimes(1);
    expect(api.listSecrets).toHaveBeenCalledTimes(2);
    const next = await openDeleteDialog(second.name);
    expect(next.queryByRole('alert')).toBeNull();
    expect(next.getByRole('textbox')).toHaveValue('');
  });

  it('ignores a late refusal for A while confirming B and clears the error on cancel', async () => {
    let fail!: (error: ApiError) => void;
    const pending = new Promise<never>((_, reject) => {
      fail = reject;
    });
    vi.mocked(api.listSecrets).mockResolvedValue([first, second]);
    vi.mocked(api.deleteSecret)
      .mockReturnValueOnce(pending)
      .mockRejectedValueOnce(new ApiError(500, 'internal detail'));
    renderPage();
    await openDeleteDialog(first.name);
    await confirmDelete();
    expect(api.deleteSecret).toHaveBeenCalledWith(first.name);
    await userEvent.keyboard('{Escape}');
    const dialog = await openDeleteDialog(second.name);
    await act(async () => {
      fail(new ApiError(403, 'denied'));
      await expect(pending).rejects.toBeInstanceOf(ApiError);
    });
    expect(dialog.queryByRole('alert')).toBeNull();
    expect(dialog.getByText(/mail-bind/)).toBeVisible();
    await confirmDelete();
    expect(api.deleteSecret).toHaveBeenLastCalledWith(second.name);
    expect(await dialog.findByRole('alert')).toHaveTextContent(/удаление секрета.*обновите список/);
    expect(toasts.error).not.toHaveBeenCalled();
    await userEvent.keyboard('{Escape}');
    const reopened = await openDeleteDialog(first.name);
    expect(reopened.queryByRole('alert')).toBeNull();
    expect(reopened.getByRole('textbox')).toHaveValue('');
  });
});

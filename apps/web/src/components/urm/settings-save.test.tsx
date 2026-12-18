import { useState } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';
import { toast } from 'sonner';
import { api, type Source } from '@/api';
import { ApiError, ApiValidationError } from '@/api/http';
import { I18nProvider } from '@/i18n/I18nProvider';
import { permissionLabel } from '@/lib/vocabulary';
import { renderPeople } from '@/test/people-render';
import { RolesSettings } from './roles-settings';
import { SourceCreateButton, SourceDialog } from './source-dialog';

const actor = vi.hoisted(() => ({ subject: 'test-user', permissions: ['people.read'] }));

vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({ me: actor, can: () => false }),
}));

vi.mock('sonner', () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

afterEach(() => {
  actor.permissions = ['people.read'];
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

const privateText = 'private-response-do-not-display';

it('keeps the role draft and associates only the relevant errors through three rejections', async () => {
  const user = userEvent.setup();
  vi.spyOn(api, 'listRoles').mockResolvedValue([]);
  const create = vi.fn()
    .mockRejectedValueOnce(new ApiError(409, privateText))
    .mockRejectedValueOnce(new ApiValidationError({
      message: 'Validation failed',
      violations: [{ path: '/permissions/0', code: 'invalid', message: privateText }],
    }))
    .mockRejectedValueOnce(new ApiError(403, privateText))
    .mockResolvedValueOnce({ name: 'finance', builtin: false, permissions: ['people.read'] });
  vi.spyOn(api, 'createRole').mockImplementation(create);
  const update = vi.spyOn(api, 'updateRole').mockRejectedValue(new Error('unexpected update'));
  renderPeople(<RolesSettings />, { withSession: false });
  await user.click(screen.getByRole('button', { name: 'Создать роль' }));
  const dialog = within(await screen.findByRole('dialog'));
  const input = dialog.getByRole('textbox', { name: 'Имя роли' });
  const submit = dialog.getByRole('button', { name: 'Создать' });
  const permission = dialog.getByRole('checkbox');
  await user.click(submit);
  expect(input).toHaveFocus();
  expect(input).toHaveAccessibleDescription(/от 2 до 64/);
  await user.type(input, 'taken');
  await user.click(submit);
  const group = dialog.getByRole('group', { name: 'Права доступа' });
  expect(group).toHaveFocus();
  expect(group).toHaveAccessibleDescription(/хотя бы один доступ/);
  expect(create).not.toHaveBeenCalled();
  await user.click(permission);
  await user.click(submit);
  await dialog.findByText(/уже существует/);
  expect(input).toHaveFocus();
  expect(input).toHaveAccessibleDescription(/Введите другое имя/);
  expect(input).toHaveValue('taken');
  expect(permission).toBeChecked();
  await user.click(permission);
  expect(input).toHaveAccessibleDescription(/Введите другое имя/);
  await user.click(permission);
  await user.clear(input);
  await user.type(input, 'finance');
  await user.click(submit);
  await dialog.findByText('Не удалось создать роль. Проверьте имя и доступы.');
  expect(group).toHaveFocus();
  expect(group).toHaveAttribute('aria-invalid', 'true');
  expect(group).toHaveAccessibleDescription(/Не удалось создать роль/);
  expect(input).not.toHaveAttribute('aria-invalid', 'true');
  expect(input).toHaveValue('finance');
  expect(permission).toBeChecked();
  expect(document.body).not.toHaveTextContent(privateText);
  expect(toast.success).not.toHaveBeenCalled();
  await user.click(submit);
  const denied = await dialog.findByText(/Недостаточно прав/);
  expect(denied).toHaveFocus();
  expect(input).not.toHaveAttribute('aria-invalid', 'true');
  expect(group).not.toHaveAttribute('aria-invalid', 'true');
  expect(input).toHaveValue('finance');
  expect(permission).toBeChecked();
  expect(document.body).not.toHaveTextContent(privateText);
  expect(toast.success).not.toHaveBeenCalled();
  await user.click(submit);
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  const expected = { name: 'finance', permissions: ['people.read'] };
  expect(create).toHaveBeenCalledTimes(4);
  expect(create).toHaveBeenNthCalledWith(2, expected);
  expect(create).toHaveBeenNthCalledWith(3, expected);
  expect(create).toHaveBeenNthCalledWith(4, expected);
  expect(update).not.toHaveBeenCalled();
  expect(toast.success).toHaveBeenCalledTimes(1);
  expect(screen.queryByText(/Недостаточно прав/)).toBeNull();
});

it('preserves source settings, focuses the rejected parameter and retries a connection failure unchanged', async () => {
  const user = userEvent.setup();
  const list = vi.fn().mockResolvedValue([{
    kind: 'demo',
    package: 'demo',
    config_schema: {
      type: 'object',
      title: 'Demo',
      properties: { host: { type: 'string', title: 'Host' } },
      required: ['host'],
    },
  }]);
  vi.spyOn(api, 'listProviders').mockImplementation(list);
  const secrets = vi.spyOn(api, 'listSecrets').mockResolvedValue([]);
  const create = vi.fn()
    .mockRejectedValueOnce(new ApiError(409, privateText))
    .mockRejectedValueOnce(new ApiValidationError({
      message: 'Validation failed',
      violations: [{ path: '/config/host', code: 'invalid', message: privateText }],
    }))
    .mockRejectedValueOnce(new TypeError(privateText))
    .mockResolvedValueOnce({ name: 'new-source' });
  vi.spyOn(api, 'createSource').mockImplementation(create);
  const update = vi.spyOn(api, 'updateSource').mockRejectedValue(new Error('unexpected update'));
  renderPeople(<SourceCreateButton />, { withSession: false });
  const open = screen.getByRole('button');
  await user.click(open);
  const dialog = within(await screen.findByRole('dialog'));
  const radio = await dialog.findByRole('radio');
  const name = dialog.getByRole('textbox');
  const submit = dialog.getByRole('button', { name: 'Добавить источник' });
  await user.click(submit);
  expect(name).toHaveAccessibleDescription(/Введите имя источника/);
  expect(create).not.toHaveBeenCalled();
  await user.click(radio);
  await user.type(name, 'taken');
  const host = dialog.getAllByRole('textbox').find((field) => field !== name);
  if (!host) throw new Error('Missing host field');
  await user.type(host, 'first');
  await user.click(dialog.getByText('Дополнительные настройки'));
  const approval = dialog.getByRole('checkbox');
  await user.click(approval);
  await user.click(submit);
  await dialog.findByText(/уже существует/);
  expect(name).toHaveFocus();
  expect(name).toHaveAccessibleDescription(/Введите другое имя/);
  expect(host).toHaveValue('first');
  expect(approval).toBeChecked();
  await user.clear(name);
  await user.type(name, 'new-source');
  await user.click(submit);
  await dialog.findByText(/Сервер отклонил параметр/);
  expect(host).toHaveFocus();
  expect(host).toHaveAccessibleDescription(/Сервер отклонил параметр/);
  expect(name).not.toHaveAttribute('aria-invalid', 'true');
  await user.clear(host);
  await user.type(host, 'second');
  await user.click(submit);
  const offline = await dialog.findByText(/Проверьте связь/);
  expect(offline).toHaveFocus();
  expect(host).not.toHaveAttribute('aria-invalid', 'true');
  expect(name).toHaveValue('new-source');
  expect(host).toHaveValue('second');
  expect(approval).toBeChecked();
  expect(document.body).not.toHaveTextContent(privateText);
  expect(toast.success).not.toHaveBeenCalled();
  await user.click(submit);
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  const expected = {
    name: 'new-source', kind: 'demo', config: { host: 'second' }, requires_person_approval: true,
  };
  expect(create).toHaveBeenCalledTimes(4);
  expect(create).toHaveBeenNthCalledWith(3, expected);
  expect(create).toHaveBeenNthCalledWith(4, expected);
  expect(secrets).not.toHaveBeenCalled();
  expect(update).not.toHaveBeenCalled();
  expect(toast.success).toHaveBeenCalledTimes(1);
  await user.click(open);
  await screen.findByRole('radio');
  expect(screen.queryByText(/Проверьте связь/)).toBeNull();
  expect(screen.getByRole('textbox')).toHaveValue('');
});

async function tabToSubmit(user: ReturnType<typeof userEvent.setup>, submit: HTMLElement) {
  for (let step = 0; step < 10 && document.activeElement !== submit; step += 1) {
    await user.tab();
  }
  expect(submit).toHaveFocus();
}

async function submitWithKeyboard(user: ReturnType<typeof userEvent.setup>, submit: HTMLElement) {
  await tabToSubmit(user, submit);
  await user.keyboard('{Enter}');
}

async function reopenWithKeyboard(user: ReturnType<typeof userEvent.setup>, opener: HTMLElement) {
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(opener).toHaveFocus();
  });
  await user.keyboard('{Enter}');
  return within(await screen.findByRole('dialog'));
}

it('drops a revoked check between Escape and Enter and submits only the new selection', async () => {
  const user = userEvent.setup();
  vi.spyOn(api, 'listRoles').mockResolvedValue([]);
  const create = vi.spyOn(api, 'createRole').mockResolvedValue({
    name: 'finance', builtin: false, permissions: ['audit.read'],
  });
  renderPeople(<RolesSettings />, { withSession: false });
  const opener = screen.getByRole('button', { name: 'Создать роль' });
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  await user.type(dialog.getByRole('textbox'), 'finance');
  await user.click(dialog.getByRole('checkbox'));
  await user.keyboard('{Escape}');
  await waitFor(() => expect(opener).toHaveFocus());
  actor.permissions = ['audit.read'];
  const restored = await reopenWithKeyboard(user, opener);
  const scopes = { name: 'Права доступа' };
  const hint = 'Отметьте действия, которые сможет выполнять участник роли.';
  const notice = 'Сняты отметки с прав, которые больше нельзя выдать.';
  const group = restored.getByRole('group', scopes);
  expect(restored.getByRole('textbox')).toHaveValue('finance');
  expect(restored.getByRole('checkbox')).not.toBeChecked();
  expect(restored.getByText(notice)).toBeVisible();
  expect(group).toHaveAccessibleDescription(`${hint} ${notice}`);
  await user.click(restored.getByRole('button', { name: 'Создать' }));
  expect(create).not.toHaveBeenCalled();
  expect(group).toHaveFocus();
  expect(group).toHaveAccessibleDescription(`${hint} ${notice} Выберите хотя бы один доступ.`);

  await user.keyboard('{Escape}');
  const retry = await reopenWithKeyboard(user, opener);
  const retryGroup = retry.getByRole('group', scopes);
  await waitFor(() => expect(retryGroup).toHaveFocus());
  expect(retry.getByText(notice)).toBeVisible();
  expect(retry.getByRole('checkbox')).not.toBeChecked();
  await user.click(retry.getByRole('checkbox'));
  expect(retryGroup).toHaveAccessibleDescription(hint);
  expect(retryGroup).not.toHaveAttribute('aria-invalid', 'true');
  expect(retry.queryByText(notice)).toBeNull();
  expect(create).not.toHaveBeenCalled();
  await submitWithKeyboard(user, retry.getByRole('button', { name: 'Создать' }));
  const fresh = await reopenWithKeyboard(user, opener);
  expect(create).toHaveBeenCalledTimes(1);
  expect(create).toHaveBeenCalledWith({ name: 'finance', permissions: ['audit.read'] });
  expect(fresh.getByRole('textbox')).toHaveValue('');
  expect(fresh.getByRole('checkbox')).not.toBeChecked();
  expect(fresh.queryByText(notice)).toBeNull();
});

it('keeps role-owned checks and prunes revoked grants while editing a restored role', async () => {
  const user = userEvent.setup();
  const role = { name: 'alpha', builtin: false, permissions: ['sources.read'] };
  vi.spyOn(api, 'listRoles').mockResolvedValue([role]);
  const update = vi.fn().mockResolvedValue({ ...role, permissions: ['audit.read', 'sources.read'] });
  vi.spyOn(api, 'updateRole').mockImplementation(update);
  const client = new QueryClient();
  const { rerender } = render(<RolesSettings />, {
    wrapper: ({ children }) => (
      <QueryClientProvider client={client}>
        <I18nProvider>{children}</I18nProvider>
      </QueryClientProvider>
    ),
  });
  const opener = await screen.findByRole('button', { name: 'Изменить роль alpha' });
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  await user.click(dialog.getByRole('checkbox', { checked: false }));
  await user.keyboard('{Escape}');
  await waitFor(() => expect(opener).toHaveFocus());
  actor.permissions = ['people.read', 'audit.read'];
  const restored = await reopenWithKeyboard(user, opener);
  expect(restored.getAllByRole('checkbox', { checked: true })).toHaveLength(2);
  await user.click(restored.getByRole('checkbox', { checked: false }));
  actor.permissions = ['audit.read'];
  rerender(<RolesSettings />);
  expect(restored.getAllByRole('checkbox', { checked: true })).toHaveLength(2);
  expect(restored.getByRole('group', { name: 'Права доступа' })).toHaveAccessibleDescription(
    /Сняты отметки с прав/,
  );
  actor.permissions = ['people.read', 'audit.read'];
  rerender(<RolesSettings />);
  expect(restored.getByRole('checkbox', { checked: false })).toBeVisible();
  await user.click(restored.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  expect(update).toHaveBeenCalledTimes(1);
  expect(update).toHaveBeenCalledWith('alpha', ['audit.read', 'sources.read']);
});

it('restores the role name and focuses missing permissions after Escape before the first request', async () => {
  const user = userEvent.setup();
  vi.spyOn(api, 'listRoles').mockResolvedValue([]);
  const create = vi.spyOn(api, 'createRole').mockResolvedValue({
    name: 'finance', builtin: false, permissions: ['people.read'],
  });
  renderPeople(<RolesSettings />, { withSession: false });
  const opener = screen.getByRole('button', { name: 'Создать роль' });
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  await user.type(dialog.getByRole('textbox', { name: 'Имя роли' }), 'finance');
  await user.click(dialog.getByRole('button', { name: 'Создать' }));
  const permissions = { name: 'Права доступа' };
  expect(dialog.getByRole('group', permissions)).toHaveFocus();
  expect(dialog.getByRole('alert')).toHaveTextContent('Выберите хотя бы один доступ.');
  expect(create).not.toHaveBeenCalled();

  await user.keyboard('{Escape}');
  const restored = await reopenWithKeyboard(user, opener);
  expect(restored.getByRole('textbox', { name: 'Имя роли' })).toHaveValue('finance');
  const group = restored.getByRole('group', permissions);
  await waitFor(() => expect(group).toHaveFocus());
  expect(group).toHaveAttribute('aria-invalid', 'true');
  expect(group).toHaveAccessibleDescription(/Выберите хотя бы один доступ/);
  expect(restored.getByRole('alert')).toHaveTextContent('Выберите хотя бы один доступ.');
  const permission = restored.getByRole('checkbox');
  expect(permission).not.toBeChecked();
  await user.click(permission);
  expect(group).not.toHaveAttribute('aria-invalid', 'true');
  expect(group).not.toHaveAccessibleDescription(/Выберите хотя бы один доступ/);
  expect(restored.queryByRole('alert')).toBeNull();
  expect(create).not.toHaveBeenCalled();
  await submitWithKeyboard(user, restored.getByRole('button', { name: 'Создать' }));

  const fresh = await reopenWithKeyboard(user, opener);
  expect(create).toHaveBeenCalledTimes(1);
  expect(create).toHaveBeenCalledWith({ name: 'finance', permissions: ['people.read'] });
  expect(toast.success).toHaveBeenCalledTimes(1);
  expect(fresh.getByRole('textbox')).toHaveValue('');
  expect(fresh.getByRole('checkbox')).not.toBeChecked();
  expect(fresh.getByRole('group', permissions)).not.toHaveAttribute('aria-invalid', 'true');
  expect(fresh.queryByRole('alert')).toBeNull();
});

it('restores source settings and focuses the missing parameter after Escape before the first request', async () => {
  const user = userEvent.setup();
  vi.spyOn(api, 'listProviders').mockImplementation(vi.fn().mockResolvedValue([{
    kind: 'demo',
    package: 'demo',
    config_schema: {
      type: 'object',
      title: 'Demo',
      properties: {
        host: { type: 'string', title: 'Host' },
        database: { type: 'string', title: 'Database' },
      },
      required: ['host', 'database'],
    },
  }]));
  const create = vi.fn().mockResolvedValue({ name: 'demo-source' });
  vi.spyOn(api, 'createSource').mockImplementation(create);
  renderPeople(<SourceCreateButton />, { withSession: false });
  const opener = screen.getByRole('button');
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  await user.click(await dialog.findByRole('radio'));
  await user.type(dialog.getByRole('textbox', { name: 'Название' }), 'demo-source');
  await user.type(dialog.getByRole('textbox', { name: 'Host' }), 'first');
  await user.click(dialog.getByText('Дополнительные настройки'));
  await user.click(dialog.getByRole('checkbox'));
  await user.click(dialog.getByRole('button', { name: 'Добавить источник' }));
  const required = 'Заполните обязательные параметры подключения.';
  expect(dialog.getByText(required)).toBeVisible();
  expect(dialog.getByRole('textbox', { name: 'Database' })).toHaveFocus();
  expect(create).not.toHaveBeenCalled();

  await user.keyboard('{Escape}');
  const restored = await reopenWithKeyboard(user, opener);
  expect(restored.getByRole('textbox', { name: 'Название' })).toHaveValue('demo-source');
  expect(await restored.findByRole('textbox', { name: 'Host' })).toHaveValue('first');
  const database = restored.getByRole('textbox', { name: 'Database' });
  await waitFor(() => expect(database).toHaveFocus());
  expect(database).toHaveValue('');
  expect(database).toHaveAttribute('aria-invalid', 'true');
  expect(database).toHaveAccessibleDescription(/Обязательное поле/);
  expect(restored.getByText(required)).toHaveAttribute('role', 'alert');
  await user.keyboard('reports');
  expect(database).toHaveValue('reports');
  expect(database).not.toHaveAttribute('aria-invalid', 'true');
  expect(database).not.toHaveAccessibleDescription(/Обязательное поле/);
  expect(restored.queryByRole('alert')).toBeNull();
  expect(create).not.toHaveBeenCalled();
  await submitWithKeyboard(user, restored.getByRole('button', { name: 'Добавить источник' }));

  const fresh = await reopenWithKeyboard(user, opener);
  expect(create).toHaveBeenCalledTimes(1);
  expect(create).toHaveBeenCalledWith({
    name: 'demo-source', kind: 'demo', config: { host: 'first', database: 'reports' },
    requires_person_approval: true,
  });
  expect(toast.success).toHaveBeenCalledTimes(1);
  expect(fresh.getByRole('textbox', { name: 'Название' })).toHaveValue('');
  const radio = await fresh.findByRole('radio');
  expect(radio).not.toBeChecked();
  expect(fresh.queryByRole('alert')).toBeNull();
  await user.click(radio);
  expect(fresh.getByRole('textbox', { name: 'Host' })).toHaveValue('');
  const freshDatabase = fresh.getByRole('textbox', { name: 'Database' });
  expect(freshDatabase).toHaveValue('');
  expect(freshDatabase).not.toHaveAttribute('aria-invalid', 'true');
  expect(freshDatabase).not.toHaveAccessibleDescription(/Обязательное поле/);
  expect(fresh.queryByRole('alert')).toBeNull();
});

it('focuses a cleared nested database, preserves its hint and retries from the keyboard', async () => {
  const user = userEvent.setup();
  vi.spyOn(api, 'listProviders').mockImplementation(vi.fn().mockResolvedValue([{
    kind: 'demo',
    package: 'demo',
    config_schema: {
      type: 'object',
      title: 'Demo',
      properties: {
        database: { type: 'string', title: 'Optional database' },
        connection: { $ref: '#/$defs/Connection' },
      },
      required: ['connection'],
      $defs: {
        Connection: {
          type: 'object',
          properties: {
            host: { type: 'string', title: 'Host', description: 'Адрес сервера.' },
            database: { type: 'string', title: 'Database', description: 'Имя базы.' },
          },
          required: ['host', 'database'],
        },
      },
    },
  }]));
  const create = vi.fn()
    .mockRejectedValueOnce(new ApiValidationError({
      message: 'Validation failed',
      violations: [{ path: '/config/connection/host', code: 'invalid', message: privateText }],
    }))
    .mockResolvedValueOnce({ name: 'reports-source' });
  vi.spyOn(api, 'createSource').mockImplementation(create);
  renderPeople(<SourceCreateButton />, { withSession: false });
  const opener = screen.getByRole('button');
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  await user.click(await dialog.findByRole('radio'));
  await user.type(dialog.getByRole('textbox', { name: 'Название' }), 'reports-source');
  await user.type(dialog.getByRole('textbox', { name: 'Host' }), 'first');
  const optional = dialog.getByRole('textbox', { name: 'Optional database' });
  await user.type(optional, 'optional');
  await user.clear(optional);
  const database = dialog.getByRole('textbox', { name: 'Database' });
  await user.type(database, 'main');
  await user.clear(database);
  expect(database).toHaveAccessibleDescription('Имя базы.');
  expect(database).not.toHaveAttribute('aria-invalid', 'true');
  const submit = { name: 'Добавить источник' };
  await submitWithKeyboard(user, dialog.getByRole('button', submit));
  const required = 'Заполните обязательные параметры подключения.';
  expect(dialog.getByText(required)).toHaveAttribute('role', 'alert');
  expect(optional).not.toHaveAttribute('aria-invalid', 'true');
  expect(database).toHaveFocus();
  expect(database).toHaveAttribute('aria-invalid', 'true');
  expect(database).toHaveAccessibleDescription('Имя базы. Обязательное поле');
  expect(create).not.toHaveBeenCalled();

  await user.keyboard('{Escape}');
  const restored = await reopenWithKeyboard(user, opener);
  const field = await restored.findByRole('textbox', { name: 'Database' });
  const host = restored.getByRole('textbox', { name: 'Host' });
  const save = restored.getByRole('button', submit);
  await waitFor(() => expect(field).toHaveFocus());
  expect(field).toHaveValue('');
  expect(field).toHaveAccessibleDescription('Имя базы. Обязательное поле');
  await user.keyboard('main');
  expect(field).toHaveValue('main');
  expect(field).toHaveAccessibleDescription('Имя базы.');
  expect(restored.queryByRole('alert')).toBeNull();
  await submitWithKeyboard(user, save);
  const rejected = await restored.findByText(/Сервер отклонил параметр/);
  await waitFor(() => expect(host).toHaveFocus());
  await user.clear(field);
  expect(field).toHaveAccessibleDescription('Имя базы. Обязательное поле');
  expect(host).toHaveAccessibleDescription(/Адрес сервера\. Сервер отклонил параметр/);
  expect(host).toHaveAttribute('aria-invalid', 'true');
  expect(rejected).toBeVisible();
  expect(document.body).not.toHaveTextContent(privateText);
  await user.clear(host);
  await user.type(host, 'second');
  expect(rejected).not.toBeInTheDocument();
  expect(host).toHaveAccessibleDescription('Адрес сервера.');
  await submitWithKeyboard(user, save);
  expect(create).toHaveBeenCalledTimes(1);
  expect(field).toHaveFocus();
  expect(field).toHaveAttribute('aria-invalid', 'true');
  await user.keyboard('reports');
  expect(field).toHaveValue('reports');
  expect(field).not.toHaveAttribute('aria-invalid', 'true');
  expect(field).toHaveAccessibleDescription('Имя базы.');
  expect(restored.queryByRole('alert')).toBeNull();
  await submitWithKeyboard(user, save);
  const fresh = await reopenWithKeyboard(user, opener);
  expect(create).toHaveBeenCalledTimes(2);
  expect(create).toHaveBeenNthCalledWith(2, {
    name: 'reports-source', kind: 'demo', requires_person_approval: false,
    config: { database: '', connection: { host: 'second', database: 'reports' } },
  });
  expect(toast.success).toHaveBeenCalledTimes(1);
  expect(fresh.getByRole('textbox', { name: 'Название' })).toHaveValue('');
  await user.click(await fresh.findByRole('radio'));
  const empty = fresh.getByRole('textbox', { name: 'Database' });
  expect(empty).toHaveValue('');
  expect(empty).not.toHaveAttribute('aria-invalid', 'true');
  expect(empty).toHaveAccessibleDescription('Имя базы.');
  expect(fresh.queryByRole('alert')).toBeNull();
});

it('keeps the host rejection separate from missing settings until a keyboard retry succeeds', async () => {
  const user = userEvent.setup();
  vi.spyOn(api, 'listProviders').mockImplementation(vi.fn().mockResolvedValue([{
    kind: 'demo',
    package: 'demo',
    config_schema: {
      type: 'object',
      title: 'Demo',
      properties: {
        host: { type: 'string', title: 'Host', description: 'Адрес сервера.' },
        database: { type: 'string', title: 'Database' },
      },
      required: ['host', 'database'],
    },
  }]));
  const create = vi.fn()
    .mockRejectedValueOnce(new ApiValidationError({
      message: 'Validation failed',
      violations: [{ path: '/config/host', code: 'invalid', message: privateText }],
    }))
    .mockResolvedValueOnce({ name: 'demo-source' });
  vi.spyOn(api, 'createSource').mockImplementation(create);
  renderPeople(<SourceCreateButton />, { withSession: false });
  const opener = screen.getByRole('button');
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  await user.click(await dialog.findByRole('radio'));
  const host = dialog.getByRole('textbox', { name: 'Host' });
  const database = dialog.getByRole('textbox', { name: 'Database' });
  const submit = dialog.getByRole('button', { name: 'Добавить источник' });
  await user.type(dialog.getByRole('textbox', { name: 'Название' }), 'demo-source');
  await user.type(host, 'first');
  await user.type(database, 'main');
  await user.click(submit);

  const rejected = 'Сервер отклонил параметр подключения. Проверьте значение и повторите сохранение.';
  const required = 'Заполните обязательные параметры подключения.';
  const rejectionId = (await dialog.findByText(rejected)).id;
  expect(rejectionId).not.toBe('');
  await waitFor(() => expect(host).toHaveFocus());
  const settings = { name: 'demo-source', kind: 'demo', requires_person_approval: false };
  expect(create).toHaveBeenNthCalledWith(1, {
    ...settings, config: { host: 'first', database: 'main' },
  });

  function expectHostRejection() {
    const alert = dialog.getByText(rejected);
    expect(alert).toBeVisible();
    expect(alert).toHaveAttribute('role', 'alert');
    expect(alert).toHaveAttribute('id', rejectionId);
    expect(host).toHaveValue('first');
    expect(host).toHaveAttribute('aria-invalid', 'true');
    expect(host.getAttribute('aria-describedby')?.split(' ')).toContain(rejectionId);
    expect(host).toHaveAccessibleDescription(`Адрес сервера. ${rejected}`);
    expect(database).not.toHaveAccessibleDescription(/Сервер отклонил параметр/);
    expect(document.body).not.toHaveTextContent(privateText);
  }

  expectHostRejection();
  await user.type(database, '2');
  expect(database).toHaveValue('main2');
  expectHostRejection();
  await user.clear(database);
  expect(database).toHaveValue('');
  const missing = dialog.getByText(required);
  expect(missing).toBeVisible();
  expect(missing).toHaveAttribute('role', 'alert');
  expect(missing.id).not.toBe('');
  expect(missing.id).not.toBe(rejectionId);
  function expectDatabaseRequired() {
    expect(dialog.getByText(required)).toBeVisible();
    expect(database).toHaveValue('');
    expect(database).toHaveAttribute('aria-invalid', 'true');
    expect(database).toHaveAccessibleDescription('Обязательное поле');
    expect(database.getAttribute('aria-describedby')?.split(' ')).not.toContain(rejectionId);
  }
  expectDatabaseRequired();
  expectHostRejection();
  await user.click(submit);
  expect(create).toHaveBeenCalledTimes(1);
  expectDatabaseRequired();
  expectHostRejection();

  await user.clear(host);
  expect(dialog.queryByText(rejected)).toBeNull();
  expect(dialog.getByText(required)).toBeVisible();
  await user.type(host, 'second');
  expect(host).not.toHaveAttribute('aria-invalid', 'true');
  expect(host).toHaveAccessibleDescription('Адрес сервера.');
  expect(host.getAttribute('aria-describedby')?.split(' ')).not.toContain(rejectionId);
  expectDatabaseRequired();
  await submitWithKeyboard(user, submit);
  await waitFor(() => expect(database).toHaveFocus());
  expectDatabaseRequired();
  expect(dialog.queryByText(rejected)).toBeNull();
  expect(host).toHaveValue('second');
  expect(host).not.toHaveAttribute('aria-invalid', 'true');
  expect(host).toHaveAccessibleDescription('Адрес сервера.');
  expect(create).toHaveBeenCalledTimes(1);
  expect(toast.success).not.toHaveBeenCalled();
  await user.keyboard('reports');
  expect(database).toHaveValue('reports');
  expect(database).not.toHaveAttribute('aria-invalid', 'true');
  expect(database).not.toHaveAccessibleDescription(/Обязательное поле/);
  expect(dialog.queryByText(required)).toBeNull();
  expect(dialog.queryByRole('alert')).toBeNull();
  expect(create).toHaveBeenCalledTimes(1);
  await submitWithKeyboard(user, submit);
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(opener).toHaveFocus();
  });
  expect(create).toHaveBeenCalledTimes(2);
  expect(create).toHaveBeenNthCalledWith(2, {
    ...settings, config: { host: 'second', database: 'reports' },
  });
  expect(toast.success).toHaveBeenCalledTimes(1);

  await user.keyboard('{Enter}');
  const fresh = within(await screen.findByRole('dialog'));
  const radio = await fresh.findByRole('radio');
  expect(radio).not.toBeChecked();
  expect(fresh.getByRole('textbox', { name: 'Название' })).toHaveValue('');
  expect(fresh.queryByRole('alert')).toBeNull();
  await user.click(radio);
  const freshHost = fresh.getByRole('textbox', { name: 'Host' });
  expect(freshHost).toHaveValue('');
  expect(freshHost).not.toHaveAttribute('aria-invalid', 'true');
  expect(freshHost).toHaveAccessibleDescription('Адрес сервера.');
  const freshDatabase = fresh.getByRole('textbox', { name: 'Database' });
  expect(freshDatabase).toHaveValue('');
  expect(freshDatabase).not.toHaveAttribute('aria-invalid', 'true');
  expect(freshDatabase).not.toHaveAccessibleDescription(/Обязательное поле|Сервер отклонил параметр/);
  expect(fresh.queryByRole('alert')).toBeNull();
  await user.keyboard('{Escape}');
  await waitFor(() => expect(opener).toHaveFocus());
  expect(create).toHaveBeenCalledTimes(2);
});

it('does not restore a corrected name error and discards the draft on explicit cancellation', async () => {
  const user = userEvent.setup();
  vi.spyOn(api, 'listRoles').mockResolvedValue([]);
  const create = vi.spyOn(api, 'createRole').mockRejectedValueOnce(new ApiError(409, privateText));
  renderPeople(<RolesSettings />, { withSession: false });
  const opener = screen.getByRole('button', { name: 'Создать роль' });
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  const input = dialog.getByRole('textbox');
  await user.type(input, 'taken');
  await user.click(dialog.getByRole('checkbox'));
  await user.click(dialog.getByRole('button', { name: 'Создать' }));
  await dialog.findByText(/Введите другое имя/);
  await user.clear(input);
  await user.type(input, 'available');
  expect(dialog.queryByRole('alert')).toBeNull();
  await user.keyboard('{Escape}');
  await waitFor(() => expect(opener).toHaveFocus());
  await user.keyboard('{Enter}');
  const restored = within(await screen.findByRole('dialog'));
  expect(restored.getByRole('textbox')).toHaveValue('available');
  expect(restored.getByRole('textbox')).not.toHaveAttribute('aria-invalid', 'true');
  expect(restored.getByRole('checkbox')).toBeChecked();
  expect(restored.queryByRole('alert')).toBeNull();
  await user.click(restored.getByRole('button', { name: 'Отмена' }));
  await waitFor(() => expect(opener).toHaveFocus());
  await user.keyboard('{Enter}');
  const fresh = within(await screen.findByRole('dialog'));
  expect(fresh.getByRole('textbox')).toHaveValue('');
  expect(fresh.getByRole('checkbox')).not.toBeChecked();
  expect(fresh.queryByRole('alert')).toBeNull();
  expect(create).toHaveBeenCalledTimes(1);
});

function delayedSave() {
  let resolve!: () => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<void>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

it.each(['Escape', 'Отмена'] as const)('%s: keeps revoked grants unchecked after a late 403 and retry', async (close) => {
  const user = userEvent.setup();
  actor.permissions = ['audit.read', 'people.read'];
  const role = { name: 'alpha', builtin: false, permissions: ['audit.read'] };
  vi.spyOn(api, 'listRoles').mockResolvedValue([role]);
  const first = delayedSave();
  const update = vi.spyOn(api, 'updateRole')
    .mockImplementationOnce(() => first.promise.then(() => role))
    .mockResolvedValueOnce(role);
  const client = new QueryClient();
  const { rerender } = render(<RolesSettings />, {
    wrapper: ({ children }) => (
      <QueryClientProvider client={client}>
        <I18nProvider>{children}</I18nProvider>
      </QueryClientProvider>
    ),
  });
  const opener = await screen.findByRole('button', { name: 'Изменить роль alpha' });
  const people = { name: permissionLabel('people.read', 'ru') };
  const audit = { name: permissionLabel('audit.read', 'ru') };
  const save = { name: 'Сохранить' };
  const scopes = { name: 'Права доступа' };
  const hint = 'Отметьте действия, которые сможет выполнять участник роли.';
  const notice = 'Сняты отметки с прав, которые больше нельзя выдать.';
  await user.click(opener);
  const dialog = within(await screen.findByRole('dialog'));
  await user.click(dialog.getByRole('checkbox', people));
  await user.click(dialog.getByRole('button', save));
  await waitFor(() => expect(update).toHaveBeenNthCalledWith(1, 'alpha', ['audit.read', 'people.read']));
  actor.permissions = ['audit.read'];
  rerender(<RolesSettings />);
  expect(await dialog.findByText(notice)).toBeVisible();
  expect(dialog.queryByRole('checkbox', people)).toBeNull();
  expect(dialog.getByRole('checkbox', audit)).toBeChecked();
  expect(dialog.getByRole('button', save)).toBeDisabled();
  if (close === 'Escape') {
    await user.keyboard('{Escape}');
  } else {
    await user.click(dialog.getByRole('button', { name: close }));
  }
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(opener).toHaveFocus();
  });
  await act(async () => {
    first.reject(new ApiError(403, privateText));
    await first.promise.catch(() => undefined);
  });
  await waitFor(() => expect(client.isMutating()).toBe(0));
  expect(toast.success).not.toHaveBeenCalled();
  actor.permissions = ['audit.read', 'people.read'];
  rerender(<RolesSettings />);
  const restored = await reopenWithKeyboard(user, opener);
  const denied = await restored.findByRole('alert');
  expect(denied).toHaveTextContent(/Недостаточно прав для сохранения/);
  await waitFor(() => expect(denied).toHaveFocus());
  expect(document.body).not.toHaveTextContent(privateText);
  expect(restored.getByText(notice)).toBeVisible();
  expect(restored.getByRole('group', scopes)).toHaveAccessibleDescription(`${hint} ${notice}`);
  expect(restored.getByRole('checkbox', audit)).toBeChecked();
  expect(restored.getByRole('checkbox', people)).not.toBeChecked();
  expect(update).toHaveBeenCalledTimes(1);
  await submitWithKeyboard(user, restored.getByRole('button', save));
  const fresh = await reopenWithKeyboard(user, opener);
  expect(update.mock.calls).toEqual([
    ['alpha', ['audit.read', 'people.read']],
    ['alpha', ['audit.read']],
  ]);
  expect(toast.success).toHaveBeenCalledTimes(1);
  expect(fresh.queryByRole('alert')).toBeNull();
  expect(fresh.queryByText(notice)).toBeNull();
  expect(fresh.getByRole('group', scopes)).toHaveAccessibleDescription(hint);
  expect(fresh.getByRole('checkbox', audit)).toBeChecked();
  expect(fresh.getByRole('checkbox', people)).not.toBeChecked();
  expect(fresh.getByRole('button', save)).toBeEnabled();
});

it.each(['draft', 'late success', 'late rejection'] as const)(
  'isolates a recreated role from its previous edit: %s',
  async (scenario) => {
    const user = userEvent.setup();
    actor.permissions = ['people.read', 'audit.read'];
    const original = { name: 'alpha', builtin: false, permissions: ['audit.read'] };
    const recreated = { ...original, permissions: ['audit.read'] };
    let rows = [original];
    vi.spyOn(api, 'listRoles').mockImplementation(() => Promise.resolve(rows));
    const remove = vi.spyOn(api, 'deleteRole').mockImplementation(() => {
      rows = [];
      return Promise.resolve(null);
    });
    const create = vi.spyOn(api, 'createRole').mockImplementation(() => {
      rows = [recreated];
      return Promise.resolve(recreated);
    });
    const pending = delayedSave();
    const update = vi.spyOn(api, 'updateRole').mockResolvedValue(recreated);
    const inFlight = scenario !== 'draft';
    if (inFlight) {
      update.mockImplementationOnce(() =>
        pending.promise.then(() => ({ ...original, permissions: ['people.read'] })),
      );
    } else {
      remove.mockRejectedValueOnce(new ApiError(409, privateText));
    }
    renderPeople(<RolesSettings />, { withSession: false });
    const edit = { name: 'Изменить роль alpha' };
    const save = { name: 'Сохранить' };
    const cancel = { name: 'Отмена' };
    const audit = { name: permissionLabel('audit.read', 'ru') };
    const people = { name: permissionLabel('people.read', 'ru') };
    async function open(name: string) {
      await user.click(await screen.findByRole('button', { name }));
      return within(await screen.findByRole('dialog'));
    }
    function expectClean(dialog: ReturnType<typeof within>) {
      expect(dialog.getByRole('checkbox', audit)).toBeChecked();
      expect(dialog.getByRole('checkbox', people)).not.toBeChecked();
      expect(dialog.getByRole('button', save)).toBeEnabled();
      expect(dialog.queryByRole('alert')).toBeNull();
      expect(dialog.getByRole('group', { name: 'Права доступа' })).toHaveAccessibleDescription(
        'Отметьте действия, которые сможет выполнять участник роли.',
      );
    }

    const opener = await screen.findByRole('button', edit);
    await user.click(opener);
    const old = within(await screen.findByRole('dialog'));
    await user.click(old.getByRole('checkbox', audit));
    await user.click(old.getByRole('checkbox', people));
    if (inFlight) {
      await user.click(old.getByRole('button', save));
      await waitFor(() => expect(update).toHaveBeenNthCalledWith(1, 'alpha', ['people.read']));
    }
    await user.keyboard('{Escape}');
    await waitFor(() => expect(opener).toHaveFocus());

    if (!inFlight) {
      const denied = await open('Удалить роль alpha');
      await user.click(denied.getByRole('button', { name: 'Удалить' }));
      await waitFor(() => expect(toast.error).toHaveBeenCalledTimes(1));
      await user.click(denied.getByRole('button', cancel));
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
      const restored = await open(edit.name);
      expect(restored.getByRole('checkbox', people)).toBeChecked();
      expect(restored.getByRole('checkbox', audit)).not.toBeChecked();
      expect(update).not.toHaveBeenCalled();
      await user.keyboard('{Escape}');
      await waitFor(() => expect(opener).toHaveFocus());
    }

    const deletion = await open('Удалить роль alpha');
    await user.click(deletion.getByRole('button', { name: 'Удалить' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
      expect(screen.queryByRole('button', edit)).toBeNull();
    });
    expect(remove).toHaveBeenCalledTimes(inFlight ? 1 : 2);
    expect(remove).toHaveBeenLastCalledWith('alpha');
    const creation = await open('Создать роль');
    await user.type(creation.getByRole('textbox'), 'alpha');
    await user.click(creation.getByRole('checkbox', audit));
    await user.click(creation.getByRole('button', { name: 'Создать' }));
    const newOpener = await screen.findByRole('button', edit);
    expect(create).toHaveBeenCalledTimes(1);
    expect(create).toHaveBeenCalledWith({ name: 'alpha', permissions: ['audit.read'] });
    await user.click(newOpener);
    const fresh = within(await screen.findByRole('dialog'));
    expectClean(fresh);
    const submit = fresh.getByRole('button', save);
    await tabToSubmit(user, submit);
    if (inFlight) {
      await act(async () => {
        if (scenario === 'late success') pending.resolve();
        else pending.reject(new ApiError(403, privateText));
        await pending.promise.catch(() => undefined);
      });
      expect(submit).toHaveFocus();
      expectClean(fresh);
      expect(toast.error).not.toHaveBeenCalled();
    }
    expect(toast.success).toHaveBeenCalledTimes(2);
    expect(update).toHaveBeenCalledTimes(inFlight ? 1 : 0);
    await user.keyboard('{Enter}');
    const saved = await reopenWithKeyboard(user, newOpener);
    expect(update).toHaveBeenCalledTimes(inFlight ? 2 : 1);
    expect(update).toHaveBeenLastCalledWith('alpha', ['audit.read']);
    expect(toast.success).toHaveBeenCalledTimes(3);
    expectClean(saved);
    await user.click(saved.getByRole('checkbox', people));
    await user.click(saved.getByRole('button', cancel));
    expectClean(await reopenWithKeyboard(user, newOpener));
    expect(update).toHaveBeenCalledTimes(inFlight ? 2 : 1);
  },
);

it.each(['draft', 'late success', 'late rejection', 'open editor', 'equal replacement'] as const)(
  'isolates an externally recreated role in the same query client: %s',
  async (scenario) => {
    const user = userEvent.setup();
    actor.permissions = ['audit.read', 'people.read'];
    const original = { name: 'alpha', builtin: false, permissions: ['audit.read'] };
    const recreated = { ...original, permissions: ['audit.read'] };
    const list = vi.spyOn(api, 'listRoles').mockResolvedValueOnce([original]).mockResolvedValue([recreated]);
    const pending = delayedSave();
    const inFlight = scenario === 'late success' || scenario === 'late rejection';
    const update = vi.spyOn(api, 'updateRole').mockResolvedValue(recreated);
    if (inFlight) {
      update.mockImplementationOnce(() =>
        pending.promise.then(() => ({ ...original, permissions: ['people.read'] })),
      );
    }
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const queryKey = ['settings', 'roles'];
    const refetch = () => client.refetchQueries({ queryKey, exact: true });
    render(
      <QueryClientProvider client={client}>
        <I18nProvider><RolesSettings /></I18nProvider>
      </QueryClientProvider>,
    );
    const edit = { name: 'Изменить роль alpha' };
    const save = { name: 'Сохранить' };
    const audit = { name: permissionLabel('audit.read', 'ru') };
    const people = { name: permissionLabel('people.read', 'ru') };
    const opener = await screen.findByRole('button', edit);
    await user.click(opener);
    const old = within(await screen.findByRole('dialog'));
    await user.click(old.getByRole('checkbox', audit));
    await user.click(old.getByRole('checkbox', people));
    if (inFlight) {
      await submitWithKeyboard(user, old.getByRole('button', save));
      await waitFor(() => expect(update).toHaveBeenNthCalledWith(1, 'alpha', ['people.read']));
    }
    await user.keyboard('{Escape}');
    await waitFor(() => expect(opener).toHaveFocus());

    if (scenario === 'open editor') {
      const restored = await reopenWithKeyboard(user, opener);
      const loading = delayedSave();
      list.mockImplementationOnce(() => loading.promise.then(() => [original]));
      let request!: Promise<void>;
      act(() => { request = refetch(); });
      expect(client.isFetching({ queryKey })).toBe(1);
      expect(restored.getByRole('checkbox', people)).toBeChecked();
      await act(async () => {
        loading.reject(new ApiError(403, privateText));
        await request;
      });
      expect(client.getQueryState(queryKey)?.status).toBe('error');
      expect(screen.getByRole('dialog')).toBeVisible();
      expect(restored.getByRole('checkbox', people)).toBeChecked();
      expect(restored.getByRole('checkbox', audit)).not.toBeChecked();
    }
    if (scenario !== 'equal replacement') {
      list.mockResolvedValueOnce([]);
      await act(refetch);
      expect(client.getQueryData(queryKey)).toEqual([]);
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull();
        expect(screen.queryByRole('button', edit)).toBeNull();
      });
    }
    await act(refetch);
    await waitFor(() => expect(client.getQueryData(queryKey)).toEqual([recreated]));
    const newOpener = await screen.findByRole('button', edit);
    await user.click(newOpener);
    const fresh = within(await screen.findByRole('dialog'));
    function expectClean(dialog: ReturnType<typeof within>) {
      expect(dialog.getByRole('checkbox', audit)).toBeChecked();
      expect(dialog.getByRole('checkbox', people)).not.toBeChecked();
      expect(dialog.getByRole('button', save)).toBeEnabled();
      expect(dialog.queryByRole('alert')).toBeNull();
      expect(dialog.getByRole('group', { name: 'Права доступа' })).toHaveAccessibleDescription(
        'Отметьте действия, которые сможет выполнять участник роли.',
      );
    }
    expectClean(fresh);
    const submit = fresh.getByRole('button', save);
    await tabToSubmit(user, submit);
    if (inFlight) {
      await act(async () => {
        if (scenario === 'late success') pending.resolve();
        else pending.reject(new ApiError(403, privateText));
        await pending.promise.catch(() => undefined);
      });
      await waitFor(() => expect(client.isMutating()).toBe(0));
      expect(submit).toHaveFocus();
      expectClean(fresh);
    }
    expect(toast.success).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
    expect(document.body).not.toHaveTextContent(privateText);
    expect(update).toHaveBeenCalledTimes(inFlight ? 1 : 0);
    await user.keyboard('{Enter}');
    const saved = await reopenWithKeyboard(user, newOpener);
    expect(update).toHaveBeenCalledTimes(inFlight ? 2 : 1);
    expect(update).toHaveBeenLastCalledWith('alpha', ['audit.read']);
    expect(toast.success).toHaveBeenCalledTimes(1);
    expectClean(saved);
    await user.click(saved.getByRole('checkbox', people));
    await user.click(saved.getByRole('button', { name: 'Отмена' }));
    expectClean(await reopenWithKeyboard(user, newOpener));
    expect(update).toHaveBeenCalledTimes(inFlight ? 2 : 1);
  },
);

function sourceFixture(name: string): Source {
  return {
    id: name === 'alpha' ? '00000000-0000-4000-8000-000000000001' : '00000000-0000-4000-8000-000000000002',
    name,
    kind: 'demo',
    config: { host: `old-${name}` },
    requires_person_approval: false,
    can_create_person: false,
    sync_requested_at: null,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  };
}

function SourceEditors() {
  const [source, setSource] = useState<Source | null>(null);
  return (
    <>
      <div data-testid="create-source"><SourceCreateButton /></div>
      {['alpha', 'beta'].map((name) => (
        <button key={name} type="button" onClick={() => { setSource(sourceFixture(name)); }}>
          {name}
        </button>
      ))}
      <SourceDialog
        open={Boolean(source)}
        source={source}
        onOpenChange={(open) => {
          if (!open) setSource(null);
        }}
      />
    </>
  );
}

async function hostField(dialog: ReturnType<typeof within>) {
  const name = dialog.getByRole('textbox', { name: 'Название' });
  return waitFor(() => {
    const host = dialog.getAllByRole('textbox').find((field: HTMLElement) => field !== name);
    if (!host) throw new Error('Missing host field');
    return host;
  });
}

const cases = [
  { entity: 'role', mode: 'create', submit: 'Создать' },
  { entity: 'role', mode: 'edit', submit: 'Сохранить' },
  { entity: 'source', mode: 'create', submit: 'Добавить источник' },
  { entity: 'source', mode: 'edit', submit: 'Сохранить' },
] as const;

it.each(cases)(
  '$entity $mode: Escape before the first submit retains edits until explicit cancellation',
  async ({ entity, mode }) => {
    const user = userEvent.setup();
    const role = entity === 'role';
    const create = mode === 'create';
    const save = vi.fn().mockRejectedValue(new Error('Unexpected save'));
    vi.spyOn(api, 'createRole').mockImplementation(save);
    vi.spyOn(api, 'updateRole').mockImplementation(save);
    vi.spyOn(api, 'createSource').mockImplementation(save);
    vi.spyOn(api, 'updateSource').mockImplementation(save);
    vi.spyOn(api, 'listRoles').mockResolvedValue([
      { name: 'alpha', builtin: false, permissions: [] },
    ]);
    vi.spyOn(api, 'listProviders').mockImplementation(vi.fn().mockResolvedValue([{
      kind: 'demo',
      package: 'demo',
      config_schema: {
        type: 'object', title: 'Demo',
        properties: { host: { type: 'string', title: 'Host', description: 'Адрес сервера.' } },
        required: ['host'],
      },
    }]));
    renderPeople(role ? <RolesSettings /> : <SourceEditors />, { withSession: false });
    const opener = role
      ? await screen.findByRole('button', { name: create ? 'Создать роль' : 'Изменить роль alpha' })
      : create
        ? within(screen.getByTestId('create-source')).getByRole('button')
        : screen.getByRole('button', { name: 'alpha' });
    await user.click(opener);
    const dialog = within(await screen.findByRole('dialog'));
    const name = { name: role ? 'Имя роли' : 'Название' };
    if (create) await user.type(dialog.getByRole('textbox', name), role ? 'f' : 'draft-source');
    if (!role) {
      if (create) await user.click(await dialog.findByRole('radio'));
      const host = await dialog.findByRole('textbox', { name: 'Host' });
      await user.clear(host);
      await user.type(host, 'changed');
      await user.click(dialog.getByText('Дополнительные настройки'));
    }
    await user.click(dialog.getByRole('checkbox'));
    await user.keyboard('{Escape}');
    const restored = await reopenWithKeyboard(user, opener);
    const input = restored.getByRole('textbox', name);
    expect(input).toHaveValue(create ? (role ? 'f' : 'draft-source') : 'alpha');
    expect(input).not.toHaveAttribute('aria-invalid', 'true');
    if (role) {
      if (create) expect(input).toHaveAccessibleDescription(/finance-approver/);
      expect(restored.getByRole('group', { name: 'Права доступа' })).toHaveAccessibleDescription(
        'Отметьте действия, которые сможет выполнять участник роли.',
      );
    } else {
      expect(input).toHaveAccessibleDescription(create
        ? 'Например, «Основной каталог».'
        : 'Название существующего источника не меняется.');
      const host = await restored.findByRole('textbox', { name: 'Host' });
      expect(host).toHaveValue('changed');
      expect(host).toHaveAccessibleDescription('Адрес сервера.');
      await user.click(restored.getByText('Дополнительные настройки'));
    }
    expect(restored.getByRole('checkbox')).toBeChecked();
    expect(restored.queryByRole('alert')).toBeNull();
    expect(save).not.toHaveBeenCalled();
    await user.click(restored.getByRole('button', { name: 'Отмена' }));
    const fresh = await reopenWithKeyboard(user, opener);
    expect(fresh.getByRole('textbox', name)).toHaveValue(create ? '' : 'alpha');
    if (!role) {
      if (create) {
        const radio = await fresh.findByRole('radio');
        expect(radio).not.toBeChecked();
        await user.click(radio);
      }
      expect(await fresh.findByRole('textbox', { name: 'Host' })).toHaveValue(create ? '' : 'old-alpha');
      await user.click(fresh.getByText('Дополнительные настройки'));
    }
    expect(fresh.getByRole('checkbox')).not.toBeChecked();
    expect(fresh.queryByRole('alert')).toBeNull();
    expect(save).not.toHaveBeenCalled();
    expect(toast.success).not.toHaveBeenCalled();
  },
);

for (const scenario of ['same', 'another', 'denied'] as const) {
  const otherOnSuccess = scenario === 'another';
  it.each(cases)(
    scenario === 'denied'
      ? '$entity $mode: rejection before Escape, keyboard reopen, corrected draft and successful retry'
      : `$entity $mode: delayed rejection, explicit retry, success with ${otherOnSuccess ? 'another' : 'the same'} editor open`,
    async ({ entity, mode, submit }) => {
      const user = userEvent.setup();
      const role = entity === 'role';
      const create = mode === 'create';
      const first = delayedSave();
      const retry = delayedSave();
      const requests = vi.fn()
        .mockImplementationOnce(() => first.promise)
        .mockImplementationOnce(() => retry.promise);
      const unexpected = vi.fn().mockRejectedValue(new Error('Unexpected save'));
      const invalidate = vi.spyOn(QueryClient.prototype, 'invalidateQueries');
      vi.spyOn(api, 'createRole').mockImplementation(role && create ? requests : unexpected);
      vi.spyOn(api, 'updateRole').mockImplementation(role && !create ? requests : unexpected);
      vi.spyOn(api, 'createSource').mockImplementation(!role && create ? requests : unexpected);
      vi.spyOn(api, 'updateSource').mockImplementation(!role && !create ? requests : unexpected);
      vi.spyOn(api, 'listRoles').mockResolvedValue([
        { name: 'alpha', builtin: false, permissions: [] },
        { name: 'beta', builtin: false, permissions: ['people.read'] },
      ]);
      vi.spyOn(api, 'listProviders').mockImplementation(vi.fn().mockResolvedValue([{
        kind: 'demo',
        package: 'demo',
        config_schema: {
          type: 'object',
          title: 'Demo',
          properties: { host: { type: 'string', title: 'Host' } },
          required: ['host'],
        },
      }]));
      renderPeople(role ? <RolesSettings /> : <SourceEditors />, { withSession: false });
      const other = await screen.findByRole('button', { name: role ? 'Изменить роль beta' : 'beta' });
      const opener = role
        ? screen.getByRole('button', { name: create ? 'Создать роль' : 'Изменить роль alpha' })
        : create
          ? within(screen.getByTestId('create-source')).getByRole('button')
          : screen.getByRole('button', { name: 'alpha' });

      async function open(button: HTMLElement) {
        await user.click(button);
        return within(await screen.findByRole('dialog'));
      }
      async function closed(button: HTMLElement) {
        await waitFor(() => {
          expect(screen.queryByRole('dialog')).toBeNull();
          expect(button).toHaveFocus();
        });
      }
      async function checkOther() {
        const dialog = await open(other);
        expect(dialog.getByDisplayValue('beta')).toBeDisabled();
        if (!role) expect(await hostField(dialog)).toHaveValue('old-beta');
        expect(dialog.getByRole('button', { name: 'Сохранить' })).toBeEnabled();
        expect(dialog.queryByRole('alert')).toBeNull();
        return dialog;
      }
      async function checkDraft(dialog: ReturnType<typeof within>) {
        expect(dialog.getByRole('textbox', { name: role ? 'Имя роли' : 'Название' })).toHaveValue(
          !role && create ? '  alpha  ' : 'alpha',
        );
        if (role) expect(dialog.getByRole('checkbox')).toBeChecked();
        else expect(await hostField(dialog)).toHaveValue('changed');
      }
      const settings = { kind: 'demo', config: { host: 'changed' }, requires_person_approval: true };
      const permissions = ['people.read'];
      const args = role
        ? create ? [{ name: 'alpha', permissions }] : ['alpha', permissions]
        : create ? [{ name: 'alpha', ...settings }] : ['alpha', settings];
      let dialog = await open(opener);
      if (create) {
        await user.type(dialog.getByRole('textbox'), role ? 'alpha' : '  alpha  ');
        if (!role) await user.click(await dialog.findByRole('radio'));
      }
      if (!role) {
        const host = await hostField(dialog);
        await user.clear(host);
        await user.type(host, 'changed');
        await user.click(dialog.getByText('Дополнительные настройки'));
      }
      await user.click(dialog.getByRole('checkbox'));
      await user.click(dialog.getByRole('button', { name: submit }));
      await waitFor(() => expect(requests).toHaveBeenNthCalledWith(1, ...args));
      if (scenario === 'denied') {
        async function reopen() {
          await user.keyboard('{Escape}');
          await closed(opener);
          await user.keyboard('{Enter}');
          return within(await screen.findByRole('dialog'));
        }
        await act(async () => {
          first.reject(new ApiError(403, privateText));
          await first.promise.catch(() => undefined);
        });
        const denied = await dialog.findByRole('alert');
        expect(denied).toHaveTextContent(/Недостаточно прав/);
        await waitFor(() => expect(denied).toHaveFocus());
        dialog = await reopen();
        await checkDraft(dialog);
        const restored = await dialog.findByRole('alert');
        expect(restored).toHaveTextContent(/Недостаточно прав/);
        await waitFor(() => expect(restored).toHaveFocus());
        expect(requests).toHaveBeenCalledTimes(1);
        expect(document.body).not.toHaveTextContent(privateText);

        if (!role) {
          const host = await hostField(dialog);
          await user.clear(host);
          await user.type(host, 'corrected');
        } else if (create) {
          await user.type(dialog.getByRole('textbox'), '-new');
        } else {
          await user.click(dialog.getByRole('checkbox'));
        }
        dialog = await reopen();
        expect(await dialog.findByText(/Недостаточно прав/)).toBeVisible();
        if (!role) {
          expect(await hostField(dialog)).toHaveValue('corrected');
          expect(dialog.getByRole('textbox', { name: 'Название' })).toHaveValue(create ? '  alpha  ' : 'alpha');
          if (!dialog.queryByRole('checkbox')) await user.click(dialog.getByText('Дополнительные настройки'));
          expect(dialog.getByRole('checkbox')).toBeChecked();
        } else if (create) {
          expect(dialog.getByRole('textbox')).toHaveValue('alpha-new');
          expect(dialog.getByRole('checkbox')).toBeChecked();
        } else {
          const group = dialog.getByRole('group', { name: 'Права доступа' });
          expect(group).toHaveFocus();
          expect(group).toHaveAccessibleDescription(/хотя бы один доступ/);
          expect(dialog.getByRole('checkbox')).not.toBeChecked();
          await user.click(dialog.getByRole('checkbox'));
        }
        expect(requests).toHaveBeenCalledTimes(1);
        expect(invalidate).not.toHaveBeenCalled();
        expect(toast.success).not.toHaveBeenCalled();
        const corrected = { ...settings, config: { host: 'corrected' } };
        const retryArgs = role
          ? create ? [{ name: 'alpha-new', permissions }] : args
          : create ? [{ name: 'alpha', ...corrected }] : ['alpha', corrected];
        await submitWithKeyboard(user, dialog.getByRole('button', { name: submit }));
        await waitFor(() => expect(requests).toHaveBeenNthCalledWith(2, ...retryArgs));
        await act(async () => {
          retry.resolve();
          await retry.promise;
        });
        await closed(opener);
        expect(toast.success).toHaveBeenCalledTimes(1);
        await user.keyboard('{Enter}');
        const fresh = within(await screen.findByRole('dialog'));
        await checkFresh(fresh);
        return;
      }
      await user.click(dialog.getByRole('button', { name: 'Отмена' }));
      await closed(opener);
      dialog = await open(opener);
      await checkDraft(dialog);
      const blocked = dialog.getByRole('button', { name: submit });
      expect(blocked).toBeDisabled();
      await user.click(blocked);
      expect(requests).toHaveBeenCalledTimes(1);

      if (!otherOnSuccess) {
        await user.keyboard('{Escape}');
        await closed(opener);
        const different = await checkOther();
        await user.tab();
        const active = document.activeElement;
        await act(async () => {
          first.reject(new ApiError(403, privateText));
          await first.promise.catch(() => undefined);
        });
        expect(document.activeElement).toBe(active);
        expect(different.queryByRole('alert')).toBeNull();
        expect(different.getByDisplayValue('beta')).toBeInTheDocument();
        await user.keyboard('{Escape}');
        await closed(other);
        dialog = await open(opener);
      } else {
        const error = create || role
          ? new ApiError(409, privateText)
          : new ApiValidationError({
              message: 'Validation failed',
              violations: [{ path: '/config/host', code: 'invalid', message: privateText }],
            });
        await act(async () => {
          first.reject(error);
          await first.promise.catch(() => undefined);
        });
      }
      const alert = await dialog.findByRole('alert');
      const target = !otherOnSuccess
        ? alert
        : create
          ? dialog.getByRole('textbox', { name: role ? 'Имя роли' : 'Название' })
          : role
            ? dialog.getByRole('group', { name: 'Права доступа' })
            : await hostField(dialog);
      await waitFor(() => expect(target).toHaveFocus());
      if (!otherOnSuccess) expect(alert).toHaveTextContent(/Недостаточно прав/);
      else expect(target).toHaveAttribute('aria-invalid', 'true');
      await checkDraft(dialog);
      expect(document.body).not.toHaveTextContent(privateText);
      expect(requests).toHaveBeenCalledTimes(1);
      expect(invalidate).not.toHaveBeenCalled();
      expect(toast.success).not.toHaveBeenCalled();
      if (!role) {
        if (!dialog.queryByRole('checkbox')) await user.click(dialog.getByText('Дополнительные настройки'));
        expect(dialog.getByRole('checkbox')).toBeChecked();
      }
      await user.click(dialog.getByRole('button', { name: submit }));
      await waitFor(() => expect(requests).toHaveBeenNthCalledWith(2, ...args));
      expect(dialog.getByRole('alert')).toBeVisible();
      expect(dialog.getByRole('alert').closest('[inert]')).toBeNull();
      await user.keyboard('{Escape}');
      await closed(opener);
      dialog = otherOnSuccess ? await checkOther() : await open(opener);
      if (!otherOnSuccess) {
        await checkDraft(dialog);
        expect(dialog.getByRole('button', { name: submit })).toBeDisabled();
        expect(dialog.getByRole('alert').closest('[inert]')).toBeNull();
      }
      const beforeSuccess = document.activeElement;
      await act(async () => {
        retry.resolve();
        await retry.promise;
      });
      await waitFor(() => expect(toast.success).toHaveBeenCalledTimes(1));
      expect(invalidate).toHaveBeenCalledWith({ queryKey: role ? ['settings', 'roles'] : ['sources'] });
      expect(invalidate).toHaveBeenCalledTimes(role ? 2 : 1);
      if (role) expect(invalidate).toHaveBeenCalledWith({ queryKey: ['auth', 'me'] });
      if (otherOnSuccess) {
        expect(dialog.getByDisplayValue('beta')).toBeInTheDocument();
        expect(document.activeElement).toBe(beforeSuccess);
        expect(dialog.queryByRole('alert')).toBeNull();
        await user.keyboard('{Escape}');
        await closed(other);
      } else {
        await closed(opener);
      }
      await checkFresh(await open(opener));

      async function checkFresh(fresh: ReturnType<typeof within>) {
        expect(fresh.queryByRole('alert')).toBeNull();
        if (create) expect(fresh.getByRole('textbox')).toHaveValue('');
        else if (role) expect(fresh.getByRole('checkbox')).not.toBeChecked();
        else expect(await hostField(fresh)).toHaveValue('old-alpha');
        await waitFor(() => expect(fresh.getByRole('button', { name: submit })).toBeEnabled());
        expect(requests).toHaveBeenCalledTimes(2);
        expect(unexpected).not.toHaveBeenCalled();
      }
    },
  );
}

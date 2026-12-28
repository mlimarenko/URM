import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { BLOCK_DRAG_TYPE, BlockPalette, type PaletteCatalog } from './palette';

const catalog: PaletteCatalog = {
  pending: false,
  error: false,
  options: [
    {
      name: 'directory.ldap.create_user',
      package: 'urm-directory-ldap',
      ...mockPluginIdentity,
      form_check: false,
      provider_kinds: ['directory.ldap'],
      inputs_schema: {},
      outputs_schema: null,
      undo: null,
      description: 'Создаёт учётку',
    },
    {
      name: 'mail.stalwart.create_mailbox',
      package: 'urm-mail-stalwart',
      ...mockPluginIdentity,
      form_check: false,
      provider_kinds: ['mail.stalwart'],
      inputs_schema: {},
      outputs_schema: null,
      undo: null,
    },
  ],
};

function dragTransfer() {
  const store = new Map<string, string>();
  return {
    store,
    effectAllowed: 'none',
    setData(type: string, value: string) {
      store.set(type, value);
    },
    getData(type: string) {
      return store.get(type) ?? '';
    },
  };
}

function renderPalette(props: Partial<Parameters<typeof BlockPalette>[0]> = {}) {
  localStorage.setItem('urm.language', 'ru');
  return render(
    <I18nProvider>
      <BlockPalette catalog={catalog} onAdd={vi.fn()} {...props} />
    </I18nProvider>,
  );
}

it('writes the urm block payload to dataTransfer on drag', () => {
  renderPalette();
  const transfer = dragTransfer();

  fireEvent.dragStart(screen.getByRole('button', { name: 'Ожидание' }), {
    dataTransfer: transfer,
  });
  expect(transfer.store.get(BLOCK_DRAG_TYPE)).toBe('{"kind":"wait"}');

  fireEvent.click(screen.getAllByRole('group')[0]!.querySelector('summary')!);
  fireEvent.dragStart(screen.getByRole('button', { name: 'Создать пользователя' }), {
    dataTransfer: transfer,
  });
  expect(transfer.store.get(BLOCK_DRAG_TYPE)).toBe(
    '{"kind":"action","action":"directory.ldap.create_user"}',
  );
});

it('adds a form beside the selected node and exposes the same drag payload', async () => {
  const onAdd = vi.fn();
  renderPalette({ onAdd, selectedId: 'chosen' });
  const button = screen.getByRole('button', { name: 'Форма ответа' });
  await userEvent.click(button);
  expect(onAdd).toHaveBeenCalledWith({ kind: 'form', after: 'chosen' });
  const transfer = dragTransfer();
  fireEvent.dragStart(button, { dataTransfer: transfer });
  expect(transfer.store.get(BLOCK_DRAG_TYPE)).toBe('{"kind":"form"}');
});

it('adds a subflow by keyboard and exposes its drag payload', async () => {
  const onAdd = vi.fn();
  renderPalette({ onAdd, selectedId: 'chosen' });
  const button = screen.getByRole('button', { name: 'Подпроцесс' });
  button.focus();
  await userEvent.keyboard('{Enter}');
  expect(onAdd).toHaveBeenCalledWith({ kind: 'subflow', after: 'chosen' });
  const transfer = dragTransfer();
  fireEvent.dragStart(button, { dataTransfer: transfer });
  expect(transfer.store.get(BLOCK_DRAG_TYPE)).toBe('{"kind":"subflow"}');
  expect(screen.getByRole('button', { name: 'Согласование' })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Параллель' })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Слияние' })).toBeInTheDocument();
});

it('disables subflow addition in read-only mode', async () => {
  const onAdd = vi.fn();
  renderPalette({ onAdd, readOnly: true });
  const button = screen.getByRole('button', { name: 'Подпроцесс' });
  expect(button).toBeDisabled();
  expect(button).toHaveAttribute('draggable', 'false');
  await userEvent.click(button);
  expect(onAdd).not.toHaveBeenCalled();
  expect(screen.queryByRole('button', { name: 'Своё действие' })).not.toBeInTheDocument();
});

it('adds an expression step from the custom action guide', async () => {
  const onAdd = vi.fn();
  renderPalette({ onAdd, selectedId: 'chosen' });
  await userEvent.click(screen.getByRole('button', { name: 'Своё действие' }));
  await userEvent.click(screen.getByRole('button', { name: /Добавить «Присваивание»/ }));
  expect(onAdd).toHaveBeenCalledWith({ kind: 'set', after: 'chosen' });
});

it('searches by canonical ID while showing a localized action name', async () => {
  const onAdd = vi.fn();
  renderPalette({ onAdd });
  await userEvent.type(screen.getByRole('textbox'), 'directory.ldap.create_user');
  const action = screen.getByRole('button', { name: 'Создать пользователя' });
  expect(action).toBeInTheDocument();
  expect(screen.queryByText('directory.ldap.create_user')).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Создать почтовый ящик' })).not.toBeInTheDocument();
  await userEvent.click(action);
  expect(onAdd).toHaveBeenCalledWith({
    kind: 'action',
    action: 'directory.ldap.create_user',
    after: null,
  });
});

it('activates a block with Enter and inserts it next to the selection', async () => {
  const onAdd = vi.fn();
  renderPalette({ onAdd, selectedId: 'step_b' });

  const wait = screen.getByRole('button', { name: 'Ожидание' });
  wait.focus();
  await userEvent.keyboard('{Enter}');

  expect(onAdd).toHaveBeenCalledWith({ kind: 'wait', after: 'step_b' });
});

it('activates a catalog action by click, without a selection', async () => {
  const onAdd = vi.fn();
  renderPalette({ onAdd });

  await userEvent.click(screen.getAllByRole('group')[1]!.querySelector('summary')!);
  await userEvent.click(screen.getByRole('button', { name: 'Создать почтовый ящик' }));

  expect(onAdd).toHaveBeenCalledWith({
    kind: 'action',
    action: 'mail.stalwart.create_mailbox',
    after: null,
  });
});

it('has no terminal node: leaves and null branches finish execution', () => {
  renderPalette();
  expect(screen.queryByRole('button', { name: 'Конец' })).not.toBeInTheDocument();
});

it('shows localized loading, empty and error catalog states', () => {
  const { rerender } = render(
    <I18nProvider>
      <BlockPalette catalog={{ options: undefined, pending: true, error: false }} onAdd={vi.fn()} />
    </I18nProvider>,
  );
  expect(screen.getByText('Читаем каталог действий…')).toBeInTheDocument();

  rerender(
    <I18nProvider>
      <BlockPalette catalog={{ options: [], pending: false, error: false }} onAdd={vi.fn()} />
    </I18nProvider>,
  );
  expect(screen.getByText('Действий нет.')).toBeInTheDocument();

  rerender(
    <I18nProvider>
      <BlockPalette catalog={{ options: undefined, pending: false, error: true }} onAdd={vi.fn()} />
    </I18nProvider>,
  );
  expect(screen.getByRole('alert')).toHaveTextContent('Каталог действий недоступен');
});
import { mockPluginIdentity } from '@/mocks/db';

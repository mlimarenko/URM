import { createApiMock } from '@/test/mocks';
import type { LaunchForm } from '@/api';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { ProcessLaunchForm } from './process-launch-form';

const { listForms, getForm } = vi.hoisted(() => ({ listForms: vi.fn(), getForm: vi.fn() }));
vi.mock('@/api', (original) => createApiMock(original, { listForms, getForm }));

const schema = {
  type: 'object',
  title: 'Launch',
  properties: {},
  required: [],
  additionalProperties: false,
};
const catalogValue = { kind: 'catalog' as const, name: 'request' };

async function applyUnconfirmedDraft(change: ReturnType<typeof vi.fn>) {
  expect(change).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  listForms.mockResolvedValue({
    items: [{ name: 'request', title: 'Request', published: true }],
    total: 1,
  });
  getForm.mockResolvedValue({ published: true, schema });
});

describe('process-owned launch form', () => {
  it('returns keyboard focus to the trigger after Escape without changing the draft', async () => {
    const onChange = vi.fn();
    renderWithProviders(
      <ProcessLaunchForm value={{ kind: 'inline', schema }} readOnly={false} onChange={onChange} />,
    );
    const trigger = screen.getByRole('button', { name: 'Форма запуска' });
    trigger.focus();
    await userEvent.keyboard('{Enter}');
    expect(await screen.findByRole('dialog', { name: 'Форма запуска' })).toBeVisible();
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Форма запуска' })).not.toBeInTheDocument();
      expect(trigger).toHaveFocus();
    });
    expect(onChange).not.toHaveBeenCalled();
  });
  it('distinguishes the editable field title from the literal-copy target', async () => {
    renderWithProviders(
      <ProcessLaunchForm
        value={undefined}
        readOnly={false}
        onChange={vi.fn()}
        processBody={{
          schema_version: 1,
          start: 'set',
          nodes: [{ id: 'set', type: 'set' }],
          edges: [],
        }}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    await userEvent.click(screen.getByRole('button', { name: 'Добавить поле' }));
    expect(screen.getByLabelText('Название поля', { exact: true }).tagName).toBe('INPUT');
    expect(screen.getByRole('combobox', { name: 'Поле для копирования' })).toBeVisible();
  });
  it('copies a selected safe typed literal only after author confirmation', async () => {
    const change = vi.fn();
    renderWithProviders(
      <ProcessLaunchForm
        value={{
          kind: 'inline',
          schema: { ...schema, properties: { count: { type: 'integer', title: 'Count' } } },
        }}
        readOnly={false}
        onChange={change}
        processBody={{
          schema_version: 1,
          start: 'set',
          nodes: [{ id: 'set', type: 'set', values: { count: 0, private: 'secret://private' } }],
          edges: [],
        }}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toHaveValue(null);
    await userEvent.click(screen.getByRole('combobox', { name: 'Значения блоков' }));
    expect(screen.queryByRole('option', { name: 'Присваивание · private' })).toBeNull();
    await userEvent.click(screen.getByRole('option', { name: 'Присваивание · count' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Поле для копирования' }));
    await userEvent.click(screen.getByRole('option', { name: 'Count' }));
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toHaveValue(null);
    await userEvent.click(screen.getByRole('button', { name: 'Задать по умолчанию' }));
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toHaveValue(0);
    await applyUnconfirmedDraft(change);
    expect(change).toHaveBeenCalledWith({
      kind: 'inline',
      schema: {
        ...schema,
        properties: { count: { type: 'integer', title: 'Count', default: 0 } },
        'x-urm-order': ['count'],
      },
    });
  });
  it('does not fetch the selected catalog version without publish permission', async () => {
    renderWithProviders(
      <SessionContext.Provider
        value={{ me: null, query: {} as SessionValue['query'], can: () => false }}
      >
        <ProcessLaunchForm value={catalogValue} readOnly onChange={vi.fn()} />
      </SessionContext.Provider>,
      { withSession: false },
    );
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    expect(getForm).not.toHaveBeenCalled();
    expect(screen.queryByRole('button', { name: 'Применить к черновику' })).not.toBeInTheDocument();
  });

  it.each<{ value: LaunchForm | undefined }>([
    { value: undefined },
    { value: { kind: 'catalog', name: '' } },
  ])(
    'does not fetch a catalog version for an inline or incomplete selection %j',
    async ({ value }) => {
      renderWithProviders(<ProcessLaunchForm value={value} readOnly={false} onChange={vi.fn()} />);
      await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
      expect(getForm).not.toHaveBeenCalled();
    },
  );

  it.each([{ published: false }])(
    'rejects an unpublished catalog selection %j',
    async (selected) => {
      getForm.mockResolvedValue({ ...selected, schema });
      renderWithProviders(
        <ProcessLaunchForm value={catalogValue} readOnly={false} onChange={vi.fn()} />,
      );
      await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
      await waitFor(() => {
        expect(getForm).toHaveBeenCalledWith('request');
      });
      expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
    },
  );

  it('keeps an invalid local draft unready', async () => {
    renderWithProviders(
      <ProcessLaunchForm
        value={{ kind: 'inline', schema: { ...schema, title: '' } }}
        readOnly={false}
        onChange={vi.fn()}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
  });

  it('authors a local field without creating a catalog form and only applies on confirmation', async () => {
    const change = vi.fn();
    renderWithProviders(<ProcessLaunchForm value={undefined} readOnly={false} onChange={change} />);
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    await userEvent.click(screen.getByRole('button', { name: 'Добавить поле' }));
    await userEvent.type(screen.getByLabelText('Машинное имя'), 'login');
    await userEvent.type(screen.getByLabelText('Название поля'), 'Login');
    await applyUnconfirmedDraft(change);
    expect(change).toHaveBeenCalledWith({
      kind: 'inline',
      schema: {
        ...schema,
        title: 'Форма запуска',
        properties: { login: { type: 'string', title: 'Login' } },
        'x-urm-order': ['login'],
      },
    });
    expect(listForms).not.toHaveBeenCalled();
  });

  it('applies a current catalog reference without a version selector', async () => {
    const change = vi.fn();
    renderWithProviders(
      <ProcessLaunchForm value={catalogValue} readOnly={false} onChange={change} />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeEnabled();
    });
    expect(getForm).toHaveBeenCalledWith('request');
    expect(screen.queryByRole('combobox', { name: 'Опубликованная версия формы' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect(change).toHaveBeenCalledWith(catalogValue);
  });

  it('keeps the old definition when local edits are canceled', async () => {
    const change = vi.fn();
    renderWithProviders(
      <ProcessLaunchForm value={{ kind: 'inline', schema }} readOnly={false} onChange={change} />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    await userEvent.type(screen.getByLabelText('Название'), 'Changed');
    await userEvent.click(screen.getByRole('button', { name: 'Отмена' }));
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    expect(screen.getByLabelText('Название')).toHaveValue('Launch');
    expect(change).not.toHaveBeenCalled();
  });

  it('shows a missing form without inventing fields or allowing edits', async () => {
    renderWithProviders(<ProcessLaunchForm value={undefined} readOnly onChange={vi.fn()} />);
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText(/Форма запуска/)).toBeInTheDocument();
    expect(within(dialog).queryByRole('button', { name: 'Добавить поле' })).toBeNull();
  });
});

import { useState } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { SaveGuardContext, type SaveGuard } from './save-guard';
import { WhenField } from './when-field';
import type { EditorAction } from '../model/editor-state';
import type { ReferenceGroup } from './references';

const references: ReferenceGroup[] = [
  {
    namespace: 'form',
    options: ['form.enabled', 'form.team', 'form.password'],
    fields: [
      { name: 'enabled', secret: false, schema: { type: 'boolean', title: 'Включён' } },
      {
        name: 'team',
        secret: false,
        schema: {
          type: 'string',
          title: 'Отдел',
          enum: ['ops', 'hr'],
          'x-urm-enum-labels': ['Эксплуатация', 'Кадры'],
        },
      },
      { name: 'password', secret: true, schema: { type: 'string', title: 'Пароль' } },
      { name: 'count', secret: false, schema: { type: 'integer', title: 'Количество' } },
    ],
  },
];

function Harness({
  initial,
  dispatch,
}: Readonly<{ initial: string; dispatch: (action: EditorAction) => void }>) {
  const [value, setValue] = useState(initial);
  return (
    <WhenField
      index={2}
      label="Ветка"
      value={value}
      references={references}
      describedBy="errors"
      violations={[]}
      dispatch={(action) => {
        dispatch(action);
        if (action.type === 'setEdgeWhen') setValue(action.when ?? '');
      }}
    />
  );
}

describe('shared when visual editor', () => {
  it('keeps incomplete numeric drafts visible and vetoes saving their stale expression', async () => {
    const dispatch = vi.fn();
    const guards = new Set<SaveGuard>();
    render(
      <I18nProvider>
        <SaveGuardContext.Provider
          value={({ guard }) => {
            guards.add(guard);
            return () => {
              guards.delete(guard);
            };
          }}
        >
          <Harness initial="form.count >= 3" dispatch={dispatch} />
        </SaveGuardContext.Provider>
      </I18nProvider>,
    );
    const input = screen.getByRole('textbox', { name: 'Ветка: Значение' });
    fireEvent.change(input, { target: { value: '-' } });
    expect(input).toHaveValue('-');
    expect(screen.getByRole('alert')).toHaveTextContent('Введите значение указанного типа.');
    expect(
      (await Promise.all([...guards].map((guard) => Promise.resolve(guard())))).every(Boolean),
    ).toBe(false);
    expect(dispatch).not.toHaveBeenCalled();
    fireEvent.change(input, { target: { value: '9007199254740993' } });
    expect(input).toHaveValue('9007199254740993');
    expect(
      (await Promise.all([...guards].map((guard) => Promise.resolve(guard())))).every(Boolean),
    ).toBe(false);
    expect(screen.getByRole('alert')).toHaveTextContent('Введите значение указанного типа.');
    expect(dispatch).not.toHaveBeenCalled();
    fireEvent.change(input, { target: { value: '-3' } });
    expect(
      (await Promise.all([...guards].map((guard) => Promise.resolve(guard())))).every(Boolean),
    ).toBe(true);
    expect(dispatch).toHaveBeenLastCalledWith(
      expect.objectContaining({ when: 'form.count >= -3' }),
    );
  });
  it('uses human enum labels, excludes secrets, and writes the same bare typed string', async () => {
    const dispatch = vi.fn();
    render(
      <I18nProvider>
        <Harness initial='form.team == "ops"' dispatch={dispatch} />
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('combobox', { name: 'Ветка: Значение' }));
    expect(screen.getByRole('option', { name: 'Эксплуатация' })).toBeInTheDocument();
    expect(screen.queryByRole('option', { name: 'Пароль' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('option', { name: 'Кадры' }));
    expect(dispatch).toHaveBeenLastCalledWith(
      expect.objectContaining({ type: 'setEdgeWhen', index: 2, when: 'form.team == "hr"' }),
    );
    await userEvent.click(screen.getByRole('combobox', { name: 'Ветка: Поле формы' }));
    await userEvent.click(screen.getByRole('option', { name: 'Включён' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Ветка: Значение' }));
    await userEvent.click(screen.getByRole('option', { name: 'Нет' }));
    expect(dispatch).toHaveBeenLastCalledWith(
      expect.objectContaining({ when: 'form.enabled == False' }),
    );
  });
  it('keeps unsafe existing integer syntax in advanced mode without rewriting', () => {
    const dispatch = vi.fn();
    render(
      <I18nProvider>
        <Harness initial="form.count == 9007199254740993" dispatch={dispatch} />
      </I18nProvider>,
    );
    expect(screen.getByRole('textbox', { name: 'Ветка' })).toHaveValue(
      'form.count == 9007199254740993',
    );
    expect(screen.getByRole('button', { name: 'Конструктор условия' })).toBeDisabled();
    expect(dispatch).not.toHaveBeenCalled();
  });
  it('switches a recognized expression without changing its bytes, and locks unrecognized syntax in advanced mode', () => {
    const dispatch = vi.fn();
    const { unmount } = render(
      <I18nProvider>
        <Harness initial="form.enabled != True" dispatch={dispatch} />
      </I18nProvider>,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Выражение Jinja' }));
    expect(screen.getByRole('textbox', { name: 'Ветка' })).toHaveValue('form.enabled != True');
    fireEvent.click(screen.getByRole('button', { name: 'Конструктор условия' }));
    expect(dispatch).not.toHaveBeenCalled();
    unmount();
    render(
      <I18nProvider>
        <Harness initial="run.id and form.enabled" dispatch={dispatch} />
      </I18nProvider>,
    );
    expect(screen.getByRole('textbox', { name: 'Ветка' })).toHaveValue('run.id and form.enabled');
    expect(screen.getByRole('button', { name: 'Конструктор условия' })).toBeDisabled();
    expect(dispatch).not.toHaveBeenCalled();
  });
});

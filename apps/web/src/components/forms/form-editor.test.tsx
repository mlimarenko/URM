import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { FormEditor } from './form-editor';
import {
  FORM_FIELD_LIMIT,
  emptyFormDraft,
  newFormField,
  formDraftFromSchema,
  formDraftProblem,
  type FormDraft,
} from './form-editor-model';

function Harness({ initial }: Readonly<{ initial: FormDraft }>) {
  const [draft, setDraft] = useState(initial);
  return <FormEditor draft={draft} onChange={setDraft} />;
}

function draftWith(...fields: FormDraft['fields']): FormDraft {
  return { title: 'Форма', description: '', fields };
}

describe('form editor', () => {
  it('authors typed visibility with keyboard controls and retains a visible invalid-condition diagnostic', async () => {
    const draft = formDraftFromSchema({
      type: 'object',
      title: 'Conditional',
      properties: {
        enabled: { type: 'boolean', title: 'Enabled' },
        note: { type: 'string', title: 'Note' },
        credential: { type: 'string', title: 'Credential', writeOnly: true },
      },
    });
    const changed = vi.fn<(draft: FormDraft) => void>();
    function ConditionalHarness() {
      const [value, setValue] = useState(draft);
      return (
        <>
          <FormEditor
            draft={value}
            onChange={(next) => {
              changed(next);
              setValue(next);
            }}
          />
          <button disabled={formDraftProblem(value) !== null}>Apply</button>
        </>
      );
    }
    renderWithProviders(<ConditionalHarness />);
    await userEvent.click(screen.getByRole('button', { name: 'Настроить поле «Note»' }));
    const mode = screen.getByRole('combobox', { name: 'Видимость' });
    await userEvent.click(mode);
    await userEvent.click(screen.getByRole('option', { name: 'Показать, если' }));
    expect(screen.getByRole('combobox', { name: 'Поле формы' })).toHaveTextContent('enabled');
    await userEvent.click(screen.getByRole('combobox', { name: 'Значение' }));
    await userEvent.click(screen.getByRole('option', { name: 'True' }));
    expect(changed.mock.lastCall?.[0].fields[1]?.visibleIf).toEqual({
      field: 'enabled',
      operator: '==',
      literal: true,
    });
    expect(screen.getByRole('button', { name: 'Apply' })).toBeEnabled();
    await userEvent.click(screen.getByRole('button', { name: 'Удалить поле Enabled' }));
    expect(screen.getByRole('alert')).toHaveTextContent('Некорректное условие видимости');
    expect(screen.getByRole('button', { name: 'Apply' })).toBeDisabled();
    expect(screen.getByRole('combobox', { name: 'Поле формы' })).toHaveTextContent('enabled');
  });
  it('reorders fields using keyboard-operable buttons', async () => {
    const change = vi.fn();
    const first = { ...newFormField(), name: 'first', title: 'First' };
    const second = { ...newFormField(), name: 'second', title: 'Second' };
    renderWithProviders(<FormEditor draft={draftWith(first, second)} onChange={change} />);
    screen.getByRole('button', { name: 'Переместить поле Second выше' }).focus();
    await userEvent.keyboard('{Enter}');
    expect(change).toHaveBeenCalledWith(draftWith(second, first));
  });
  it('adds and removes a field with a labelled destructive control', async () => {
    renderWithProviders(<Harness initial={emptyFormDraft()} />);
    expect(screen.queryByLabelText('Машинное имя')).toBeNull();

    await userEvent.click(screen.getByRole('button', { name: 'Добавить поле' }));
    expect(screen.getByLabelText('Машинное имя')).toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: /Удалить поле/ }));
    expect(screen.queryByLabelText('Машинное имя')).toBeNull();
  });

  it('never offers a default control for a secret field', async () => {
    const secret = {
      ...newFormField(),
      name: 'token',
      title: 'Token',
      kind: 'secret' as const,
      hasDefault: true,
      defaultValue: 'must-not-show',
    };
    renderWithProviders(<Harness initial={draftWith(secret)} />);
    await userEvent.click(screen.getByRole('button', { name: 'Настроить поле «Token»' }));
    expect(screen.queryByRole('checkbox', { name: 'Задать значение по умолчанию' })).toBeNull();
    expect(screen.queryByLabelText('Значение по умолчанию')).toBeNull();
  });

  it('keeps a false checkbox default and a zero numeric default intact', async () => {
    const enabled = {
      ...newFormField(),
      name: 'enabled',
      title: 'Enabled',
      kind: 'checkbox' as const,
      hasDefault: true,
      defaultValue: 'false',
    };
    const count = {
      ...newFormField(),
      name: 'count',
      title: 'Count',
      kind: 'integer' as const,
      hasDefault: true,
      defaultValue: '0',
    };
    renderWithProviders(<Harness initial={draftWith(enabled, count)} />);
    expect(screen.queryByRole('spinbutton', { name: 'Значение по умолчанию' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Настроить поле «Enabled»' }));
    await userEvent.click(screen.getByRole('button', { name: 'Настроить поле «Count»' }));
    expect(screen.getByRole('checkbox', { name: 'Значение по умолчанию' })).not.toBeChecked();
    expect(screen.getByRole('spinbutton', { name: 'Значение по умолчанию' })).toHaveValue(0);
  });

  it('renders read-only without add or remove controls', async () => {
    const field = { ...newFormField(), name: 'login', title: 'Login' };
    renderWithProviders(<FormEditor draft={draftWith(field)} onChange={vi.fn()} readOnly />);
    expect(screen.queryByRole('button', { name: 'Добавить поле' })).toBeNull();
    expect(screen.queryByRole('button', { name: /Удалить поле/ })).toBeNull();
    expect(screen.getByLabelText('Название')).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Настроить поле «Login»' }));
    expect(screen.getByLabelText('Машинное имя')).toBeDisabled();
  });

  it('blocks adding fields beyond the limit', () => {
    // A stored maximum-size form has named fields, not 100 open blank editors.
    const fields = Array.from({ length: FORM_FIELD_LIMIT }, (_, index) => ({
      ...newFormField(),
      name: `field_${String(index)}`,
      title: `Поле ${String(index + 1)}`,
    }));
    renderWithProviders(<FormEditor draft={draftWith(...fields)} onChange={vi.fn()} />);
    expect(screen.getByRole('button', { name: 'Добавить поле' })).toBeDisabled();
    expect(screen.getAllByRole('button', { name: /Настроить поле/ })).toHaveLength(
      FORM_FIELD_LIMIT,
    );
    expect(screen.getByText('Достигнут предел: не более 100 полей.')).toBeInTheDocument();
  });
});

import { useState } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { SchemaForm, type SchemaFieldDecoration } from '@/components/forms/schema-form';
import { ActionBindingField } from './action-binding-field';

function BindingDecoration(field: Readonly<SchemaFieldDecoration & { contextKey?: string }>) {
  return (
    <ActionBindingField
      {...field}
      references={[{ namespace: 'steps', options: ['steps.producer.output.value'] }]}
    />
  );
}

describe('typed literal and binding composition', () => {
  it('preserves conditional expression mappings when a different input changes', () => {
    function Harness() {
      const [value, setValue] = useState<Record<string, unknown>>({
        enabled: '{{ form.enabled }}',
        detail: '{{ form.detail }}',
        name: 'a',
      });
      return (
        <I18nProvider>
          <SchemaForm
            schema={{
              type: 'object',
              properties: {
                enabled: { type: 'boolean' },
                name: { type: 'string' },
                detail: {
                  type: 'string',
                  'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
                },
              },
            }}
            value={value}
            onChange={setValue}
            secretNames={[]}
            attempted={false}
            fieldDecoration={{ component: BindingDecoration, props: {} }}
          />
          <output data-testid="mapping">{JSON.stringify(value)}</output>
        </I18nProvider>
      );
    }
    render(<Harness />);
    fireEvent.change(screen.getByRole('textbox', { name: 'name' }), { target: { value: 'b' } });
    expect(screen.getByTestId('mapping')).toHaveTextContent('{{ form.detail }}');
  });
  it('resets remembered drafts on an action context change with the same field and schema', async () => {
    function Harness() {
      const [value, setValue] = useState<Record<string, unknown>>({ field: 12.5 });
      const [contextKey, setContext] = useState('action-a');
      return (
        <I18nProvider>
          <SchemaForm
            schema={{ type: 'object', properties: { field: { type: 'number' } } }}
            value={value}
            onChange={setValue}
            secretNames={[]}
            attempted={false}
            fieldDecoration={{ component: BindingDecoration, props: { contextKey } }}
          />
          <button
            onClick={() => {
              setContext('action-b');
              setValue({ field: 99 });
            }}
          >
            Replace action
          </button>
          <output data-testid="value">{JSON.stringify(value.field)}</output>
        </I18nProvider>
      );
    }
    render(<Harness />);
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.value' }));
    await userEvent.click(screen.getByRole('button', { name: 'Replace action' }));
    expect(screen.getByRole('spinbutton', { name: 'field' })).toHaveValue(99);
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    expect(screen.getByRole('textbox', { name: 'field' })).toHaveValue('');
    expect(screen.getByText('field', { exact: true })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Значение' }));
    expect(screen.getByTestId('value')).toHaveTextContent('99');
  });
  it('retains the binding draft while editing its own numeric literal control', async () => {
    function Harness() {
      const [value, setValue] = useState<Record<string, unknown>>({ field: 12.5 });
      return (
        <I18nProvider>
          <SchemaForm
            schema={{ type: 'object', properties: { field: { type: 'number' } } }}
            value={value}
            onChange={setValue}
            secretNames={[]}
            attempted={false}
            fieldDecoration={{ component: BindingDecoration, props: {} }}
          />
        </I18nProvider>
      );
    }
    render(<Harness />);
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.value' }));
    await userEvent.click(screen.getByRole('button', { name: 'Значение' }));
    await userEvent.clear(screen.getByRole('spinbutton', { name: 'field' }));
    await userEvent.type(screen.getByRole('spinbutton', { name: 'field' }), '44');
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    expect(screen.getByRole('textbox', { name: 'field' })).toHaveValue(
      '{{ steps.producer.output.value }}',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Значение' }));
    expect(screen.getByRole('spinbutton', { name: 'field' })).toHaveValue(44);
  });
  it.each([
    [12.5, { type: 'number' }],
    [true, { type: 'boolean' }],
    [['first', 'second'], { type: 'array', items: { type: 'string' } }],
    ['restored', { type: 'string' }],
  ])(
    'displays the externally restored literal rather than an empty binding input (%j)',
    async (initial, fieldSchema) => {
      function Harness() {
        const [value, setValue] = useState<Record<string, unknown>>({ field: initial });
        return (
          <I18nProvider>
            <SchemaForm
              schema={{ type: 'object', properties: { field: fieldSchema } }}
              value={value}
              onChange={setValue}
              secretNames={[]}
              attempted={false}
              fieldDecoration={{ component: BindingDecoration, props: {} }}
            />
            <button
              onClick={() => {
                setValue({ field: initial });
              }}
            >
              Restore graph
            </button>
            <output data-testid="value">{JSON.stringify(value.field)}</output>
          </I18nProvider>
        );
      }
      render(<Harness />);
      await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
      await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
      await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.value' }));
      await userEvent.click(screen.getByRole('button', { name: 'Restore graph' }));
      expect(screen.getByTestId('value')).toHaveTextContent(JSON.stringify(initial));
      expect(screen.getByRole('button', { name: 'Значение' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
      if (typeof initial === 'number')
        expect(screen.getByRole('spinbutton', { name: 'field' })).toHaveValue(initial);
      else if (typeof initial === 'boolean')
        expect(screen.getByRole('checkbox', { name: 'field' })).toBeChecked();
      else if (Array.isArray(initial))
        expect(screen.getByRole('textbox', { name: 'field 1' })).toHaveValue(initial[0]);
      else expect(screen.getByRole('textbox', { name: 'field' })).toHaveValue(initial);
    },
  );
  it.each([
    ['boolean', true, { type: 'boolean' }],
    ['number', 12.5, { type: 'number' }],
    ['list', ['first', 'second'], { type: 'array', items: { type: 'string' } }],
    ['string', 'literal', { type: 'string' }],
  ])('round-trips %s literals without a string cast', async (_name, initial, fieldSchema) => {
    function Harness() {
      const [value, setValue] = useState<Record<string, unknown>>({ field: initial });
      return (
        <I18nProvider>
          <SchemaForm
            schema={{ type: 'object', properties: { field: fieldSchema } }}
            value={value}
            onChange={setValue}
            secretNames={[]}
            attempted={false}
            fieldDecoration={{ component: BindingDecoration, props: {} }}
          />
          <output data-testid="value">{JSON.stringify(value.field)}</output>
        </I18nProvider>
      );
    }
    render(<Harness />);
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    const option = screen.getByRole('button', { name: 'steps.producer.output.value' });
    option.focus();
    await userEvent.keyboard('{Enter}');
    expect(screen.getByTestId('value')).toHaveTextContent(
      JSON.stringify('{{ steps.producer.output.value }}'),
    );
    expect(screen.getByRole('textbox', { name: 'field' })).toHaveFocus();
    await userEvent.click(screen.getByRole('button', { name: 'Значение' }));
    expect(screen.getByTestId('value')).toHaveTextContent(JSON.stringify(initial));
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    expect(screen.getByRole('textbox', { name: 'field' })).toHaveValue(
      '{{ steps.producer.output.value }}',
    );
  });
});

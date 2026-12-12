import { useState } from 'react';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type { ActionDefinition, ProcessBody } from '@/api';
import { I18nProvider } from '@/i18n/I18nProvider';
import { mockPluginIdentity } from '@/mocks/db';
import { indexViolations } from '../model/diagnostics';
import { fieldErrorId } from './field-ids';
import { ActionInspector } from './action-inspector';
import { editorReducer, initialEditorState } from '../model/editor-state';

const outputSchema = {
  type: 'object',
  required: ['count', 'enabled', 'names', 'text', 'credential'],
  properties: {
    count: { type: 'integer' },
    enabled: { type: 'boolean' },
    names: { type: 'array', items: { type: 'string' } },
    text: { type: 'string' },
    credential: { type: 'string', writeOnly: true },
  },
};

function definition(
  name: string,
  inputs_schema: unknown,
  outputs_schema: unknown = {},
): ActionDefinition {
  return {
    name,
    package: 'fixture',
    ...mockPluginIdentity,
    form_check: false,
    provider_kinds: [],
    inputs_schema,
    outputs_schema,
    undo: null,
  };
}

function BindingInspector({
  fieldSchema,
  initial,
  inputKey = 'value',
}: Readonly<{ fieldSchema: Record<string, unknown>; initial: unknown; inputKey?: string }>) {
  const [inputType, setInputType] = useState(fieldSchema);
  const [state, setState] = useState(() =>
    initialEditorState({
      schema_version: 1,
      start: 'producer',
      nodes: [
        { id: 'consumer', type: 'action', action: 'consume', inputs: { [inputKey]: initial } },
        { id: 'producer', type: 'action', action: 'produce' },
      ],
      edges: [{ from: 'producer', to: 'consumer' }],
    }),
  );
  const body = state.doc.body;
  const consumer = body.nodes[0];
  if (!consumer) throw new Error('Missing consumer');
  return (
    <I18nProvider>
      <ActionInspector
        node={consumer}
        index={0}
        body={body}
        catalog={{
          options: [
            definition('produce', {}, outputSchema),
            definition('consume', { type: 'object', properties: { [inputKey]: inputType } }),
            definition('consume-next', { type: 'object', properties: { [inputKey]: inputType } }),
          ],
          pending: false,
          error: false,
        }}
        secretNames={[]}
        formFields={[]}
        fieldViolations={new Map()}
        onUpdate={(patch) => {
          setState(editorReducer(state, { type: 'updateNode', id: consumer.id, patch }));
        }}
      />
      <button
        type="button"
        onClick={() => {
          setInputType({ type: 'boolean' });
        }}
      >
        Change destination type
      </button>
      <output data-testid="input-value">{JSON.stringify(consumer.inputs?.[inputKey])}</output>
      <button
        type="button"
        onClick={() => {
          setState(
            editorReducer(state, {
              type: 'updateNode',
              id: consumer.id,
              patch: { action: 'consume-next', inputs: { [inputKey]: 99 } },
            }),
          );
        }}
      >
        Replace action
      </button>
    </I18nProvider>
  );
}

describe('action input binding authoring', () => {
  it('resets the same mounted input for a replacement action with an identical schema', async () => {
    render(<BindingInspector fieldSchema={{ type: 'number' }} initial={12.5} />);
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.count' }));
    await userEvent.click(screen.getByRole('button', { name: 'Replace action' }));
    expect(screen.getByRole('spinbutton', { name: 'value' })).toHaveValue(99);
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    expect(screen.getByRole('textbox', { name: 'value' })).toHaveValue('');
    await userEvent.click(screen.getByRole('button', { name: 'Значение' }));
    expect(screen.getByTestId('input-value')).toHaveTextContent('99');
  });
  it('uses the existing string source projection rather than its plugin configuration schema', async () => {
    render(
      <BindingInspector
        inputKey="source"
        fieldSchema={{ type: 'object', properties: { host: { type: 'string' } } }}
        initial="configured-source"
      />,
    );
    await userEvent.clear(screen.getByRole('textbox', { name: 'Источник' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    expect(screen.getByRole('button', { name: 'steps.producer.output.text' })).toBeVisible();
    for (const field of ['count', 'enabled', 'names', 'credential']) {
      expect(screen.queryByRole('button', { name: `steps.producer.output.${field}` })).toBeNull();
    }
    await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.text' }));
    expect(screen.getByTestId('input-value')).toHaveTextContent(
      JSON.stringify('{{ steps.producer.output.text }}'),
    );
  });

  it('preserves an unsupported inline source configuration with an explicit diagnostic', () => {
    render(
      <BindingInspector
        inputKey="source"
        fieldSchema={{ type: 'object', properties: { host: { type: 'string' } } }}
        initial={{ host: 'preserved' }}
      />,
    );
    expect(screen.getByRole('alert')).toHaveTextContent('Исходное значение сохранено');
    expect(screen.getByTestId('input-value')).toHaveTextContent(
      JSON.stringify({ host: 'preserved' }),
    );
  });
  it.each([
    [{ type: 'boolean' }, true, 'enabled'],
    [{ type: 'number' }, 12.5, 'count'],
    [{ type: 'array', items: { type: 'string' } }, ['literal'], 'names'],
  ])(
    'uses the destination type and round-trips a native literal (%j)',
    async (schema, initial, field) => {
      render(<BindingInspector fieldSchema={schema} initial={initial} />);
      await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
      await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
      const path = `steps.producer.output.${field}`;
      expect(screen.getByRole('button', { name: path })).toBeVisible();
      for (const incompatible of ['count', 'enabled', 'names', 'text', 'credential'].filter(
        (name) => name !== field,
      )) {
        expect(
          screen.queryByRole('button', { name: `steps.producer.output.${incompatible}` }),
        ).toBeNull();
      }
      screen.getByRole('button', { name: path }).focus();
      await userEvent.keyboard('{Enter}');
      expect(screen.getByTestId('input-value')).toHaveTextContent(JSON.stringify(`{{ ${path} }}`));
      await userEvent.click(screen.getByRole('button', { name: 'Значение' }));
      expect(screen.getByTestId('input-value')).toHaveTextContent(JSON.stringify(initial));
    },
  );

  it('recomputes compatibility on a changed destination schema without rewriting the graph value', async () => {
    render(<BindingInspector fieldSchema={{ type: 'number' }} initial={42} />);
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.count' }));
    await userEvent.click(screen.getByRole('button', { name: 'Change destination type' }));
    expect(screen.getByTestId('input-value')).toHaveTextContent(
      JSON.stringify('{{ steps.producer.output.count }}'),
    );
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    expect(screen.queryByRole('button', { name: 'steps.producer.output.count' })).toBeNull();
    expect(screen.getByRole('button', { name: 'steps.producer.output.enabled' })).toBeVisible();
  });

  it('reports an unsupported literal without silently changing it to false', () => {
    render(<BindingInspector fieldSchema={{ type: 'boolean' }} initial="not a boolean" />);
    expect(screen.getByRole('alert')).toHaveTextContent('Исходное значение сохранено');
    expect(screen.getByTestId('input-value')).toHaveTextContent(JSON.stringify('not a boolean'));
  });

  it('offers a classified secret source only to a direct classified secret input', async () => {
    render(
      <BindingInspector fieldSchema={{ type: 'string', writeOnly: true }} initial={undefined} />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    expect(screen.getByRole('button', { name: 'steps.producer.output.credential' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'steps.producer.output.text' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.credential' }));
    expect(screen.getByTestId('input-value')).toHaveTextContent(
      JSON.stringify('{{ steps.producer.output.credential }}'),
    );
  });

  it('associates an escaped nested server 422 path with its exact literal and binding controls', async () => {
    const body: ProcessBody = {
      schema_version: 1,
      start: 'consumer',
      nodes: [
        { id: 'consumer', type: 'action', action: 'consume', inputs: { 'a/b': { '~count': 4 } } },
      ],
      edges: [],
    };
    const node = body.nodes[0];
    if (!node) throw new Error('Missing consumer');
    const index = indexViolations(
      [
        {
          code: 'steps_reference',
          path: '/nodes/0/inputs/a~1b/~0count',
          message: 'Canonical API diagnostic',
        },
      ],
      body,
    );
    const id = fieldErrorId('consumer', 'inputs/a~1b/~0count');
    render(
      <I18nProvider>
        <ActionInspector
          node={node}
          index={0}
          body={body}
          catalog={{
            options: [
              definition('consume', {
                type: 'object',
                properties: {
                  'a/b': {
                    type: 'object',
                    properties: { '~count': { type: 'integer', title: 'Nested count' } },
                  },
                },
              }),
            ],
            pending: false,
            error: false,
          }}
          formFields={[]}
          secretNames={[]}
          fieldViolations={index.byField.get('consumer') ?? new Map()}
          onUpdate={() => undefined}
        />
      </I18nProvider>,
    );
    const literal = screen.getByRole('spinbutton', { name: 'Nested count' });
    expect(literal.getAttribute('aria-describedby')?.split(' ')).toContain(id);
    expect(literal).toHaveAttribute('aria-invalid', 'true');
    expect(document.getElementById(id)).toBe(screen.getByRole('alert'));
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    expect(screen.getByRole('textbox', { name: 'Nested count' })).toHaveAttribute(
      'aria-describedby',
      id,
    );
    expect(screen.getByRole('textbox', { name: 'Nested count' })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
  });
});

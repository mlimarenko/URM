import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { I18nProvider } from '@/i18n/I18nProvider';
import type { ProcessBody, Violation } from '@/api';
import { BlockInspector } from './block-inspector';
import type { ActionCatalog } from './types';

const body: ProcessBody = {
  schema_version: 1,
  start: 'first',
  nodes: [
    { id: 'first', type: 'action', action: 'directory.add', inputs: {} },
    { id: 'check', type: 'condition', name: 'Проверить роль' },
    { id: 'done', type: 'set', values: {}, name: 'Записать результат' },
  ],
  edges: [
    { from: 'first', to: 'check' },
    { from: 'check', to: 'done' },
  ],
};

const catalog: ActionCatalog = { options: [], pending: false, error: false };

function renderBlock(
  selection: { nodeIds: string[]; edgeIndexes: number[] },
  violations: Violation[] = [],
) {
  return render(
    <I18nProvider>
      <BlockInspector
        body={body}
        selection={selection}
        violations={violations}
        catalog={catalog}
        secretNames={[]}
        formFields={[]}
        dispatch={vi.fn()}
      />
    </I18nProvider>,
  );
}

describe('block inspector dispatch', () => {
  it('hints when nothing is selected', () => {
    renderBlock({ nodeIds: [], edgeIndexes: [] });
    expect(screen.getByText('Выберите блок или связь на холсте.')).toBeInTheDocument();
  });

  it('shows the selected node', () => {
    renderBlock({ nodeIds: ['first'], edgeIndexes: [] });
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('first');
  });

  it('shows the selected edge', () => {
    renderBlock({ nodeIds: [], edgeIndexes: [1] });
    expect(screen.getByText('Из «Проверить роль»')).toBeInTheDocument();
    expect(screen.getByText('В «Записать результат»')).toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'Следующий блок' })).toHaveTextContent(
      'Записать результат',
    );
  });

  it('summarises a multi-selection', () => {
    renderBlock({ nodeIds: ['first', 'check'], edgeIndexes: [] });
    expect(screen.getByText('Выбрано блоков: 2')).toBeInTheDocument();
  });
});

describe('field errors are attached to their input', () => {
  it.each(['node', 'edge'] as const)(
    'uses after-source availability for the %s guard and its addressed diagnostic',
    async (selection) => {
      const graph: ProcessBody = {
        ...body,
        nodes: [
          {
            id: 'first',
            type: 'form',
            form: {
              kind: 'inline',
              schema: {
                type: 'object',
                properties: {
                  value: { type: 'integer' },
                  credential: { type: 'string', writeOnly: true },
                },
                required: ['value', 'credential'],
              },
            },
          },
          ...body.nodes.slice(1),
        ],
        edges: [
          { from: 'first', to: 'check', when: 'steps.first.output.value > 0' },
          { from: 'check', to: 'done' },
        ],
      };
      render(
        <I18nProvider>
          <BlockInspector
            body={graph}
            selection={
              selection === 'node'
                ? { nodeIds: ['first'], edgeIndexes: [] }
                : { nodeIds: [], edgeIndexes: [0] }
            }
            violations={[
              {
                code: 'steps_reference',
                path: '/edges/0/when',
                message: 'Addressed API output failure',
              },
            ]}
            catalog={catalog}
            formFields={[]}
            secretNames={[]}
            dispatch={vi.fn()}
          />
        </I18nProvider>,
      );
      await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
      expect(screen.getByRole('button', { name: 'steps.first.output.value' })).toBeVisible();
      expect(screen.queryByRole('button', { name: 'steps.first.output.credential' })).toBeNull();
      const control = screen.getByRole('textbox', { name: 'Условие перехода 1' });
      expect(control).toHaveAttribute('aria-describedby', screen.getByRole('alert').id);
    },
  );
  it('links an outgoing expression error to its when input by aria-describedby', () => {
    renderBlock({ nodeIds: ['check'], edgeIndexes: [] }, [
      {
        node_id: 'check',
        code: 'expression_syntax',
        path: '/edges/1/when',
        message: 'node ‘check’ has a malformed expression: expression must not be blank',
      },
    ]);
    const textarea = screen.getByRole('textbox', { name: 'Условие перехода 1' });
    const alert = screen.getByRole('alert');
    expect(textarea).toHaveAttribute('aria-describedby', alert.id);
    expect(alert).toHaveTextContent('Проверьте выражение: оно пустое или содержит ошибку.');
  });

  it('lists node-level errors at the top and keeps them out of the field link', () => {
    renderBlock({ nodeIds: ['first'], edgeIndexes: [] }, [
      {
        node_id: 'first',
        code: 'unknown_action',
        path: '/nodes/0',
        message: 'unknown action',
      },
    ]);
    expect(screen.getByText('Ошибки блока')).toBeInTheDocument();
    expect(screen.getAllByRole('alert').length).toBeGreaterThan(0);
  });
});

import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { I18nProvider } from '@/i18n/I18nProvider';
import type { ProcessNode } from '@/api';
import { ConditionInspector } from './condition-inspector';

const node: ProcessNode = { id: 'check', type: 'condition' };

function renderCondition(dispatch = vi.fn()) {
  render(
    <I18nProvider>
      <ConditionInspector
        nodes={[node, { id: 'done', type: 'set' }, { id: 'other', type: 'set' }]}
        node={node}
        index={1}
        edges={[
          { index: 1, from: 'check', to: 'done' },
          { index: 2, from: 'check', to: 'other' },
        ]}
        edgeViolations={new Map()}
        references={[{ namespace: 'run', options: ['run.id'] }]}
        dispatch={dispatch}
      />
    </I18nProvider>,
  );
  return { dispatch };
}

describe('condition inspector', () => {
  it('names outgoing targets with canonical authored/catalog labels and keeps routing IDs', async () => {
    const dispatch = vi.fn();
    const targets = {
      nodes: [
        node,
        {
          id: 'manager',
          type: 'action',
          action: 'directory.create_user',
          name: 'Создать руководителя',
        },
        { id: 'staff', type: 'action', action: 'mail.create_mailbox' },
      ] as ProcessNode[],
      catalog: [
        {
          name: 'mail.create_mailbox',
          description: 'Создать почтовый ящик',
          content_digest: 'test',
          package: 'mail',
          form_check: false,
          provider_kinds: [],
        },
      ],
    };
    render(
      <I18nProvider>
        <ConditionInspector
          {...targets}
          node={node}
          index={0}
          edges={[
            { index: 0, from: 'check', to: 'manager' },
            { index: 1, from: 'check', to: 'staff' },
            { index: 2, from: 'check', to: null },
          ]}
          edgeViolations={new Map()}
          references={[]}
          dispatch={dispatch}
        />
      </I18nProvider>,
    );
    expect(screen.getByText('Создать руководителя')).toBeVisible();
    expect(screen.getByText('Создать почтовый ящик')).toBeVisible();
    expect(screen.getAllByText('Завершить').length).toBeGreaterThan(0);
    expect(screen.queryByText('manager')).toBeNull();
    expect(screen.queryByText('staff')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Открыть связь 2' }));
    expect(dispatch).toHaveBeenCalledWith({
      type: 'setSelection',
      selection: { nodeIds: [], edgeIndexes: [1] },
    });
  });
  it('edits only outgoing when and does not offer an ignored node expression', () => {
    renderCondition();
    expect(screen.queryByRole('textbox', { name: 'Выражение условия' })).not.toBeInTheDocument();
  });

  it('lists outgoing edges with their when, marking the default branch', () => {
    renderCondition();
    expect(screen.getByRole('textbox', { name: 'Условие перехода 1' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Условие перехода 2' })).toBeInTheDocument();
    expect(screen.getAllByText('по умолчанию')).toHaveLength(2);
  });

  it('writes an edge when by its body index', async () => {
    const { dispatch } = renderCondition();
    await userEvent.type(screen.getByRole('textbox', { name: 'Условие перехода 2' }), 'x');
    expect(dispatch).toHaveBeenCalledWith(
      expect.objectContaining({ type: 'setEdgeWhen', index: 2, when: 'x' }),
    );
  });

  it('opens an edge by selecting its body index', async () => {
    const { dispatch } = renderCondition();
    await userEvent.click(screen.getByRole('button', { name: 'Открыть связь 1' }));
    expect(dispatch).toHaveBeenCalledWith({
      type: 'setSelection',
      selection: { nodeIds: [], edgeIndexes: [1] },
    });
  });
});

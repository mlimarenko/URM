import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import type { ProcessNode, Violation } from '@/api';
import { I18nProvider } from '@/i18n/I18nProvider';
import { CanvasNode } from './canvas-node';

const violation: Violation = {
  node_id: 'a',
  code: 'graph.unreachable',
  path: '/nodes/0',
  message: 'узел недостижим от старта',
};

function renderNode(node: ProcessNode, props: Partial<Parameters<typeof CanvasNode>[0]> = {}) {
  return render(
    <I18nProvider>
      <CanvasNode
        node={node}
        position={{ x: 0, y: 0 }}
        isStart={false}
        selected={false}
        onPointerDown={vi.fn()}
        onActivate={vi.fn()}
        {...props}
      />
    </I18nProvider>,
  );
}

describe('CanvasNode', () => {
  it('keeps raw action IDs out of card summaries even without a catalog, and does not duplicate fallback aria labels', () => {
    renderNode({ id: 'opaque', type: 'action', action: 'directory.create_user' });
    const card = screen.getByTestId('canvas-node-opaque');
    expect(card).not.toHaveTextContent('directory.create_user');
    expect(card).toHaveAccessibleName('Действие, opaque');
  });
  it('uses catalog human metadata for an unnamed action', () => {
    renderNode(
      { id: 'opaque', type: 'action', action: 'directory.create_user' },
      {
        catalog: [
          {
            name: 'directory.create_user',
            description: 'Создать учётную запись',
            package: 'directory',
            content_digest: 'test',
            form_check: false,
            provider_kinds: [],
          },
        ],
      },
    );
    expect(screen.getByTitle('Создать учётную запись')).toBeInTheDocument();
  });
  it('shows a readable fallback only once alongside the start state, not the raw id', () => {
    renderNode({ id: 'check', type: 'condition' }, { isStart: true, violations: [violation] });

    expect(screen.getByText('Условие')).toBeInTheDocument();
    expect(screen.queryByText('check')).not.toBeInTheDocument();
    expect(screen.queryByText(/условие:/)).not.toBeInTheDocument();
    expect(screen.getByText('Старт')).toBeInTheDocument();
  });

  it('shows a custom label unchanged in published read-only cards', () => {
    renderNode(
      { id: 'opaque', type: 'action', name: 'Создать учётную запись' },
      { readOnly: true },
    );
    expect(screen.getByTitle('Создать учётную запись')).toBeInTheDocument();
    expect(screen.queryByText('opaque')).not.toBeInTheDocument();
    expect(screen.getByTestId('canvas-node-opaque')).toHaveAccessibleName(
      'Действие, Создать учётную запись, opaque',
    );
  });

  it('renders a violation count badge with text', () => {
    renderNode({ id: 'a', type: 'action' }, { violations: [violation] });
    expect(screen.getByText('нарушений: 1')).toBeInTheDocument();
  });

  it('renders a run status with its label, never colour alone', () => {
    renderNode({ id: 'a', type: 'action' }, { status: 'failed' });
    expect(screen.getByText('ошибка')).toBeInTheDocument();
  });

  it('describes type, id and state in the accessible name', () => {
    renderNode({ id: 'a', type: 'action' }, { isStart: true, selected: true, status: 'running' });
    const label = screen.getByTestId('canvas-node-a').getAttribute('aria-label') ?? '';
    expect(label).toContain('Действие');
    expect(label).toContain('a');
    expect(label).toContain('Старт');
    expect(label).toContain('выбран');
    expect(label).toContain('выполняется');
  });
});

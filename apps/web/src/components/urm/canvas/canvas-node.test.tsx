import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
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

  it('uses click activation only for keyboard, read-only inspection, or an armed target', () => {
    const onActivate = vi.fn();
    renderNode({ id: 'a', type: 'action' }, { onActivate });
    const card = screen.getByTestId('canvas-node-a');
    expect(card.className).not.toContain('cursor-grab');
    fireEvent.click(card, { detail: 1 });
    expect(onActivate).not.toHaveBeenCalled();
    fireEvent.click(card, { detail: 0 });
    expect(onActivate).toHaveBeenCalledWith('a');
  });

  it('lets a pointer click pick the target card while a connection is armed', () => {
    const onActivate = vi.fn();
    renderNode({ id: 'a', type: 'action' }, { connect: 'valid', onActivate });
    fireEvent.click(screen.getByTestId('canvas-node-a'), { detail: 1 });
    expect(onActivate).toHaveBeenCalledWith('a');
  });

  it('keeps read-only pointer inspection on the card', () => {
    const onActivate = vi.fn();
    renderNode({ id: 'a', type: 'action' }, { readOnly: true, onActivate });
    fireEvent.click(screen.getByTestId('canvas-node-a'), { detail: 1 });
    expect(onActivate).toHaveBeenCalledWith('a');
  });

  it('renders ports as separate labelled controls that do not select or drag the card', () => {
    const onPointerDown = vi.fn();
    const onStartConnect = vi.fn();
    const onClickOutPort = vi.fn();
    const onDropConnect = vi.fn();
    const onClickInPort = vi.fn();
    const { container } = renderNode(
      { id: 'a', type: 'action' },
      { onPointerDown, onStartConnect, onClickOutPort, onDropConnect, onClickInPort },
    );
    const portButton = (kind: 'in' | 'out'): HTMLButtonElement => {
      const element = container.querySelector<HTMLButtonElement>(`[data-port="${kind}"]`);
      if (!element) throw new Error(`missing ${kind} port`);
      return element;
    };
    const input = portButton('in');
    const output = portButton('out');
    expect(input.tagName).toBe('BUTTON');
    expect(output.tagName).toBe('BUTTON');
    expect(input).toHaveAccessibleName(expect.stringContaining('Действие'));
    expect(output).toHaveAccessibleName(expect.stringContaining('Действие'));

    fireEvent.pointerDown(output, { button: 0, pointerId: 1 });
    expect(onStartConnect).toHaveBeenCalledWith(expect.anything(), 'a');
    expect(onPointerDown).not.toHaveBeenCalled();
    fireEvent.click(output, { detail: 1 });
    expect(onClickOutPort).toHaveBeenCalledWith('a', 1);

    fireEvent.pointerUp(input, { pointerId: 1 });
    expect(onDropConnect).toHaveBeenCalledWith(expect.anything(), 'a');
    fireEvent.click(input, { detail: 1 });
    expect(onClickInPort).toHaveBeenCalledWith('a');
    expect(onPointerDown).not.toHaveBeenCalled();
  });

  it('keeps read-only ports out of keyboard and pointer authoring', () => {
    const { container } = renderNode({ id: 'a', type: 'action' }, { readOnly: true });
    const input = container.querySelector('[data-port="in"]');
    const output = container.querySelector('[data-port="out"]');
    expect(input?.tagName).toBe('SPAN');
    expect(output?.tagName).toBe('SPAN');
    expect(input).toHaveAttribute('aria-hidden', 'true');
    expect(output).toHaveAttribute('aria-hidden', 'true');
  });
});

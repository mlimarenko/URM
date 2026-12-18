import { describe, expect, it, vi } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { I18nProvider } from '@/i18n/I18nProvider';
import type { ProcessBody, ProcessNode } from '@/api';
import { NodeInspector } from './node-inspector';
import { RenameNodeContext } from './save-guard';
import type { ActionCatalog } from './types';
import type { EditorAction } from '../model/editor-state';

const body: ProcessBody = {
  schema_version: 1,
  start: 'other',
  nodes: [
    { id: 'a', type: 'action', action: 'directory.add', inputs: {} },
    { id: 'other', type: 'set', values: {} },
  ],
  edges: [{ from: 'a', to: 'other' }],
};

const emptyCatalog: ActionCatalog = { options: [], pending: false, error: false };

function renderNode(
  node: ProcessNode,
  options: {
    body?: ProcessBody;
    dispatch?: (action: EditorAction) => void;
  } = {},
) {
  const dispatch = options.dispatch ?? vi.fn<(action: EditorAction) => void>();
  const rename = vi.fn().mockResolvedValue(true);
  const result = render(
    <I18nProvider>
      <RenameNodeContext.Provider value={{ pending: false, error: false, rename }}>
        <NodeInspector
          node={node}
          index={0}
          body={options.body ?? body}
          catalog={emptyCatalog}
          secretNames={[]}
          formFields={[]}
          dispatch={dispatch}
          nodeViolations={[]}
          fieldViolations={new Map()}
          edgeViolations={new Map()}
        />
      </RenameNodeContext.Provider>
    </I18nProvider>,
  );
  return { dispatch, rename, unmount: result.unmount };
}

describe('node inspector per-type panels', () => {
  it.each<ProcessNode['type']>([
    'action',
    'condition',
    'wait',
    'set',
    'form',
    'approval',
    'parallel',
    'join',
    'subflow',
  ])('renders one canonical branch panel after identity actions for %s', (type) => {
    renderNode({ id: 'a', type });
    const caption = screen.getByText('Исходящие связи');
    expect(screen.getAllByText('Исходящие связи')).toHaveLength(1);
    expect(screen.getByRole('textbox', { name: 'Условие перехода 1' })).toBeInTheDocument();
    expect(
      screen.getByRole('button', { name: 'Удалить блок' }).compareDocumentPosition(caption) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    if (type === 'action') {
      expect(
        screen.getByRole('textbox', { name: 'Поиск действия' }).compareDocumentPosition(caption) &
          Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
    }
  });
  it('inspects catalog answer form nodes without an unsupported warning', () => {
    renderNode({
      id: 'answer',
      type: 'form',
      form: { kind: 'catalog', name: 'request' },
    });
    expect(screen.getByText('Форма ответа')).toBeInTheDocument();
    expect(screen.getByText('request')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
  it('renders the action panel with the catalog search', () => {
    renderNode({ id: 'a', type: 'action', inputs: {} });
    expect(screen.getByRole('textbox', { name: 'Поиск действия' })).toBeInTheDocument();
  });

  it('renders outgoing conditions, not an ignored node expression', () => {
    renderNode({ id: 'a', type: 'condition' });
    expect(screen.queryByRole('textbox', { name: 'Выражение условия' })).not.toBeInTheDocument();
    expect(screen.getByText('по умолчанию')).toBeInTheDocument();
  });

  it('renders the wait and set panels', () => {
    const { unmount } = renderNode({ id: 'a', type: 'wait', until: '' });
    expect(screen.getByRole('textbox', { name: 'Ждать до' })).toBeInTheDocument();
    unmount();
    renderNode({ id: 'a', type: 'set', values: {} });
    expect(screen.getByRole('button', { name: 'Добавить значение' })).toBeInTheDocument();
  });

  it('renders dedicated panels for approval, parallel, join, and subflow nodes', () => {
    const { unmount } = renderNode({ id: 'a', type: 'approval', assignees: 'ops' });
    expect(screen.getByRole('textbox', { name: 'Согласующие' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Таймаут (ISO 8601)' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    unmount();
    const { unmount: unmountParallel } = renderNode({ id: 'p', type: 'parallel' });
    expect(screen.getByText(/ветви одновременно/i)).toBeInTheDocument();
    unmountParallel();
    const { unmount: unmountJoin } = renderNode({ id: 'j', type: 'join', wait_for: 'all' });
    expect(screen.getByRole('combobox', { name: 'Режим ожидания ветвей' })).toBeInTheDocument();
    unmountJoin();
    renderNode({ id: 'a', type: 'subflow', template: 'child' });
    expect(screen.getByRole('combobox', { name: 'Дочерний процесс' })).toHaveTextContent('child');
    expect(
      screen.queryByText(/Исполнение этого типа шага пока не поддержано/),
    ).not.toBeInTheDocument();
  });
});

describe('node inspector identity', () => {
  it('edits a display name without renaming the execution id', async () => {
    const { dispatch } = renderNode({ id: 'a', type: 'action' });
    await userEvent.type(screen.getByRole('textbox', { name: 'Название' }), 'Создать почту');
    await userEvent.keyboard('{Enter}');
    expect(dispatch).toHaveBeenCalledWith({
      type: 'updateNode',
      id: 'a',
      patch: { name: 'Создать почту' },
      coalesceKey: 'node.a.name',
    });
    expect(dispatch).not.toHaveBeenCalledWith(
      expect.objectContaining({ type: 'applyRenamedBody' }),
    );
  });

  it('clears a display name by removing its key', async () => {
    const { dispatch } = renderNode({ id: 'a', type: 'action', name: 'Создать почту' });
    await userEvent.clear(screen.getByRole('textbox', { name: 'Название' }));
    await userEvent.keyboard('{Enter}');
    expect(dispatch).toHaveBeenCalledWith({
      type: 'updateNode',
      id: 'a',
      patch: { name: undefined },
      coalesceKey: 'node.a.name',
    });
  });

  it('rejects a duplicate identifier', async () => {
    const { dispatch } = renderNode({ id: 'a', type: 'action', inputs: {} });
    const input = screen.getByRole('textbox', { name: 'Идентификатор' });
    await userEvent.clear(input);
    await userEvent.type(input, 'other');
    await userEvent.tab();
    expect(dispatch).not.toHaveBeenCalled();
    expect(screen.getByRole('alert')).toHaveTextContent('Идентификатор «other» уже занят.');
  });

  it('rejects an identifier that is not a valid expression name', async () => {
    const { dispatch } = renderNode({ id: 'a', type: 'action', inputs: {} });
    const input = screen.getByRole('textbox', { name: 'Идентификатор' });
    await userEvent.clear(input);
    await userEvent.type(input, '1bad');
    await userEvent.tab();
    expect(dispatch).not.toHaveBeenCalled();
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Латиница, цифры и «_», первый символ — не цифра.',
    );
  });

  it('requests the canonical rename for a free identifier', async () => {
    const { rename } = renderNode({ id: 'a', type: 'action', inputs: {} });
    const input = screen.getByRole('textbox', { name: 'Идентификатор' });
    await userEvent.clear(input);
    await userEvent.type(input, 'renamed');
    await userEvent.tab();
    expect(rename).toHaveBeenCalledWith('a', 'renamed', '');
  });

  it('sets the start node through the model', async () => {
    const { dispatch } = renderNode({ id: 'a', type: 'action', inputs: {} });
    await userEvent.click(screen.getByRole('button', { name: 'Сделать стартовым' }));
    expect(dispatch).toHaveBeenCalledWith({ type: 'setStart', id: 'a' });
  });
});

describe('node inspector delete', () => {
  it('asks for confirmation when the node has edges and then dispatches deletion', async () => {
    const dispatch = vi.fn();
    renderNode({ id: 'a', type: 'action', action: 'directory.add', inputs: {} }, { dispatch });
    await userEvent.click(screen.getByRole('button', { name: 'Удалить блок' }));
    expect(dispatch).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText('Удалить блок «a»?')).toBeInTheDocument();
    await userEvent.click(within(dialog).getByRole('button', { name: 'Удалить' }));
    expect(dispatch).toHaveBeenNthCalledWith(1, {
      type: 'setSelection',
      selection: { nodeIds: ['a'], edgeIndexes: [] },
    });
    expect(dispatch).toHaveBeenNthCalledWith(2, { type: 'deleteSelection' });
  });

  it('deletes a node with no edges without confirmation', async () => {
    const dispatch = vi.fn();
    const lonely: ProcessBody = {
      schema_version: 1,
      start: 'a',
      nodes: [
        { id: 'a', type: 'condition' },
        { id: 'b', type: 'set', values: {} },
      ],
      edges: [],
    };
    renderNode({ id: 'a', type: 'condition' }, { body: lonely, dispatch });
    await userEvent.click(screen.getByRole('button', { name: 'Удалить блок' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(dispatch).toHaveBeenNthCalledWith(2, { type: 'deleteSelection' });
  });
});

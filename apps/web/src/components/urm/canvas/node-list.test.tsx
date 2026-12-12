import { useReducer } from 'react';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import type { ProcessBody } from '@/api';
import { I18nProvider } from '@/i18n/I18nProvider';
import { editorReducer, initialEditorState } from './model/editor-state';
import { NodeList, type NodeListProps } from './node-list';

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action', action: 'directory.ldap.create_user' },
    { id: 'b', type: 'action', inputs: { value: '{{ steps.a.output.dn }}' } },
    { id: 'c', type: 'set', values: {} },
  ],
  edges: [{ from: 'a', to: 'b' }],
};

function Harness() {
  const [state, dispatch] = useReducer(editorReducer, initialEditorState(body));
  return (
    <I18nProvider>
      <NodeList body={state.doc.body} selection={state.selection} dispatch={dispatch} />
      <output data-testid="nodes">{state.doc.body.nodes.map((node) => node.id).join(',')}</output>
      <output data-testid="edges">
        {state.doc.body.edges.map((edge) => `${edge.from}>${edge.to ?? 'null'}`).join(',')}
      </output>
      <output data-testid="selection">{state.selection.nodeIds.join(',')}</output>
    </I18nProvider>
  );
}

function renderList() {
  localStorage.setItem('urm.language', 'ru');
  return render(<Harness />);
}

function renderCatalogGraph(
  graph: ProcessBody,
  dispatch: NodeListProps['dispatch'],
  readOnly = false,
) {
  return render(
    <I18nProvider>
      <NodeList
        body={graph}
        catalog={[
          {
            name: 'mail.create',
            description: 'Создать почту',
            package: 'mail',
            content_digest: 'test',
            form_check: false,
            provider_kinds: [],
          },
        ]}
        selection={{ nodeIds: [], edgeIndexes: [] }}
        dispatch={dispatch}
        readOnly={readOnly}
      />
    </I18nProvider>,
  );
}

it('moves focus through the ordered list with the arrow keys', async () => {
  renderList();
  const first = screen.getByRole('button', { name: 'Выбрать блок «Действие» · a' });
  first.focus();

  await userEvent.keyboard('{ArrowDown}');
  expect(screen.getByRole('button', { name: 'Выбрать блок «Действие» · b' })).toHaveFocus();

  await userEvent.keyboard('{End}');
  expect(screen.getByRole('button', { name: 'Выбрать блок «Присваивание» · c' })).toHaveFocus();

  await userEvent.keyboard('{Home}');
  expect(first).toHaveFocus();
});

it('selects a block through the model', async () => {
  renderList();
  await userEvent.click(screen.getByRole('button', { name: 'Выбрать блок «Действие» · b' }));
  expect(screen.getByTestId('selection')).toHaveTextContent('b');
});

it('reorders presentation without rejecting a structurally available steps reference', async () => {
  renderList();

  await userEvent.click(screen.getByRole('button', { name: 'Опустить блок «a»' }));

  expect(screen.getByTestId('nodes')).toHaveTextContent('b,a,c');
  expect(screen.queryByRole('alert')).toBeNull();
});

it('reorders a block independently of execution order', async () => {
  renderList();

  await userEvent.click(screen.getByRole('button', { name: 'Поднять блок «c»' }));

  expect(screen.getByTestId('nodes')).toHaveTextContent('a,c,b');
});

it('connects a block to a typeahead target', async () => {
  renderList();
  await userEvent.click(screen.getByRole('button', { name: 'Связать блок «c»' }));

  const input = screen.getByRole('textbox', { name: 'Куда связать блок «c»' });
  await userEvent.type(input, 'b');
  await userEvent.keyboard('{Enter}');

  expect(screen.getByTestId('edges')).toHaveTextContent('a>b,c>b');
});

it('deletes a block and its edges through the model', async () => {
  renderList();
  await userEvent.click(screen.getByRole('button', { name: 'Удалить блок «b»' }));

  expect(screen.getByTestId('nodes')).toHaveTextContent('a,c');
  expect(screen.getByTestId('edges')).toBeEmptyDOMElement();
});

it('removes a single outgoing edge', async () => {
  renderList();
  await userEvent.click(screen.getByRole('button', { name: 'Удалить связь с «Действие»' }));

  expect(screen.getByTestId('edges')).toBeEmptyDOMElement();
});

it('uses canonical custom/catalog transition labels and Finish while readonly inspection preserves source IDs', async () => {
  const graph: ProcessBody = {
    schema_version: 1,
    start: 'source',
    nodes: [
      { id: 'source', type: 'action', name: 'Начальный шаг' },
      { id: 'custom-id', type: 'action', name: 'Личное уведомление', action: 'notify.send' },
      { id: 'catalog-id', type: 'action', action: 'mail.create' },
    ],
    edges: [
      { from: 'source', to: 'custom-id', when: 'False' },
      { from: 'source', to: 'catalog-id', when: 'False' },
      { from: 'source', to: null },
    ],
  };
  const dispatch = vi.fn();
  renderCatalogGraph(graph, dispatch, true);
  expect(screen.getByText('→ Личное уведомление · False')).toBeInTheDocument();
  expect(screen.getByText('→ Создать почту · False')).toBeInTheDocument();
  expect(screen.getByText('→ Завершить')).toBeInTheDocument();
  await userEvent.click(
    screen.getByRole('button', { name: 'Выбрать блок «Начальный шаг» · source' }),
  );
  expect(dispatch).toHaveBeenLastCalledWith({
    type: 'setSelection',
    selection: { nodeIds: ['source'], edgeIndexes: [] },
  });
  expect(graph.edges.map((edge) => edge.to)).toEqual(['custom-id', 'catalog-id', null]);
});

it('searches connect candidates by canonical human label or technical ID and routes the selected ID unchanged', async () => {
  const graph: ProcessBody = {
    ...body,
    nodes: [
      { id: 'source', type: 'action', name: 'Источник' },
      { id: 'opaque-target', type: 'action', action: 'mail.create' },
    ],
    start: 'source',
    edges: [],
  };
  const dispatch = vi.fn();
  renderCatalogGraph(graph, dispatch);
  await userEvent.click(screen.getByRole('button', { name: 'Связать блок «source»' }));
  const search = screen.getByRole('textbox', { name: 'Куда связать блок «source»' });
  await userEvent.type(search, 'почту');
  const choice = screen.getByRole('button', { name: 'Создать почту' });
  await userEvent.clear(search);
  await userEvent.type(search, 'opaque-target');
  expect(choice).toBeInTheDocument();
  await userEvent.click(choice);
  expect(dispatch).toHaveBeenLastCalledWith({
    type: 'connect',
    from: 'source',
    to: 'opaque-target',
  });
});

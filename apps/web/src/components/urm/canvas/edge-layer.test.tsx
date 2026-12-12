import { useReducer } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import type { ProcessBody } from '@/api';
import { EdgeLayer } from './edge-layer';
import { editorReducer, initialEditorState } from './model/editor-state';

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'set', values: {} },
    { id: 'b', type: 'set', values: {} },
  ],
  edges: [
    { from: 'a', to: null },
    { from: 'a', to: 'b', when: 'False' },
  ],
};

function Harness() {
  const [state, dispatch] = useReducer(editorReducer, body, initialEditorState);
  return (
    <>
      <EdgeLayer
        body={state.doc.body}
        positions={state.doc.positions}
        selection={state.selection}
        pending={null}
        onSelectEdge={(index) => {
          dispatch({ type: 'setSelection', selection: { nodeIds: [], edgeIndexes: [index] } });
        }}
        onSetWhen={(index, when) => {
          dispatch({ type: 'setEdgeWhen', index, when });
        }}
        onDeleteEdge={(index) => {
          dispatch({ type: 'disconnect', index });
        }}
      />
      <output data-testid="selection">{state.selection.edgeIndexes.join(',')}</output>
      <output data-testid="edges">{JSON.stringify(state.doc.body.edges)}</output>
    </>
  );
}

it('keeps terminal and normal edge hits distinct for a body without saved positions, selects the correct index and deletes only terminal', () => {
  render(
    <I18nProvider>
      <Harness />
    </I18nProvider>,
  );
  const terminal = screen.getByTestId('canvas-edge-hit-0');
  const normal = screen.getByTestId('canvas-edge-hit-1');
  const normalPath = normal.getAttribute('d');
  expect(terminal.getAttribute('d')).not.toBe(normalPath);
  fireEvent.pointerDown(normal);
  expect(screen.getByTestId('selection')).toHaveTextContent('1');
  fireEvent.pointerDown(terminal);
  expect(screen.getByTestId('selection')).toHaveTextContent('0');
  fireEvent.doubleClick(terminal);
  expect(screen.getByTestId('edges')).toHaveTextContent('[{"from":"a","to":"b","when":"False"}]');
  expect(screen.queryByTestId('canvas-edge-hit-1')).not.toBeInTheDocument();
  expect(screen.getByTestId('canvas-edge-hit-0')).toHaveAttribute('d', normalPath);
});

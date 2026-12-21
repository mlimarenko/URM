import { useReducer } from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import type { ProcessBody } from '@/api';
import { EdgeLayer } from './edge-layer';
import { routeEdges } from './model/edge-geometry';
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

function Harness({ zoom }: Readonly<{ zoom?: number }>) {
  const [state, dispatch] = useReducer(editorReducer, body, initialEditorState);
  return (
    <>
      <EdgeLayer
        body={state.doc.body}
        routes={routeEdges(state.doc.body, {
          a: { x: 0, y: 0, width: 224, height: 52 },
          b: { x: 0, y: 132, width: 224, height: 52 },
        })}
        selection={state.selection}
        pending={null}
        zoom={zoom}
        onSelectEdge={(index) => {
          dispatch({ type: 'setSelection', selection: { nodeIds: [], edgeIndexes: [index] } });
        }}
        onSetWhen={(index, when) => {
          dispatch({ type: 'setEdgeWhen', index, when });
        }}
      />
      <output data-testid="selection">{state.selection.edgeIndexes.join(',')}</output>
      <output data-testid="edges">{JSON.stringify(state.doc.body.edges)}</output>
    </>
  );
}

it('selects terminal and normal paths by index without deleting on a repeated click', () => {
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
  expect(screen.getByTestId('edges')).toHaveTextContent(JSON.stringify(body.edges));
});

it('exposes each edge hit target to keyboard selection with its own name', () => {
  render(
    <I18nProvider>
      <Harness />
    </I18nProvider>,
  );
  const normal = screen.getByTestId('canvas-edge-hit-1');
  expect(normal).toHaveAttribute('role', 'button');
  expect(normal).toHaveAttribute('tabindex', '0');
  expect(normal.getAttribute('aria-label')).toContain('Связь #2');
  expect(normal.getAttribute('aria-label')).toContain('False');
  normal.focus();
  fireEvent.keyDown(normal, { key: 'Enter' });
  expect(screen.getByTestId('selection')).toHaveTextContent('1');
  expect(normal).toHaveAttribute('aria-pressed', 'true');
  fireEvent.keyDown(normal, { key: ' ' });
  expect(screen.getByTestId('selection')).toHaveTextContent('1');

  const terminal = screen.getByTestId('canvas-edge-hit-0');
  fireEvent.keyDown(terminal, { key: 'Enter' });
  expect(screen.getByTestId('selection')).toHaveTextContent('0');
  expect(screen.getByTestId('edges')).toHaveTextContent(JSON.stringify(body.edges));
});

it('keeps the invisible hit stroke readable at reduced zoom', () => {
  render(
    <I18nProvider>
      <Harness zoom={0.5} />
    </I18nProvider>,
  );
  expect(screen.getByTestId('canvas-edge-hit-1')).toHaveAttribute('stroke-width', '24');
});

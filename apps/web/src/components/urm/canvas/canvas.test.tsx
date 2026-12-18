import { useReducer } from 'react';
const toasts = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }));
vi.mock('sonner', () => ({ toast: toasts }));
import { describe, expect, it, beforeEach, vi } from 'vitest';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ProcessBody } from '@/api';
import { I18nProvider } from '@/i18n/I18nProvider';
import { Canvas } from './canvas';
import { initialEditorState, editorReducer, type EditorState } from './model/editor-state';
import { type Selection, type Viewport } from './model/types';
import type { RunStepStatus } from './canvas-node';

/** The canvas reads its container box; jsdom returns zeros unless stubbed. */
function stubRect(element: HTMLElement, width = 800, height = 600): void {
  element.getBoundingClientRect = () => ({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    right: width,
    bottom: height,
    width,
    height,
    toJSON: () => ({}),
  });
}

function pointer(
  type: string,
  target: Element | Node | Document | Window,
  init: PointerEventInit = {},
): void {
  fireEvent(
    target,
    new PointerEvent(type, {
      bubbles: true,
      cancelable: true,
      button: 0,
      pointerId: 1,
      pointerType: 'mouse',
      ...init,
    }),
  );
}

function dropWithData(
  target: Element | Node | Document | Window,
  data: string,
  clientX: number,
  clientY: number,
): void {
  const event = new MouseEvent('drop', {
    bubbles: true,
    cancelable: true,
    clientX,
    clientY,
  });
  Object.defineProperty(event, 'dataTransfer', {
    value: { getData: () => data },
  });
  fireEvent(target, event);
}

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action', action: 'directory.create_user', ui: { x: 16, y: 16 } },
    { id: 'b', type: 'set', values: {}, ui: { x: 312, y: 16 } },
  ],
  edges: [],
};

/** Two nodes joined by an edge; `when` adds the inline condition. */
function bodyWithEdge(when?: string): ProcessBody {
  return {
    schema_version: 1,
    start: 'a',
    nodes: [
      { id: 'a', type: 'action', ui: { x: 16, y: 16 } },
      { id: 'b', type: 'set', values: {}, ui: { x: 312, y: 16 } },
    ],
    edges: [when === undefined ? { from: 'a', to: 'b' } : { from: 'a', to: 'b', when }],
  };
}

interface HarnessProps {
  body: ProcessBody;
  readOnly?: boolean | undefined;
  statuses?: Readonly<Record<string, RunStepStatus>> | undefined;
  initialViewport?: Viewport | undefined;
  selection?: Selection | undefined;
}

function Harness({ body: initial, readOnly, statuses, initialViewport, selection }: HarnessProps) {
  const [state, dispatch] = useReducer(editorReducer, initial, (input): EditorState => {
    const base = initialEditorState(input);
    return selection ? { ...base, selection } : base;
  });
  return (
    <I18nProvider>
      <Canvas
        state={state}
        dispatch={dispatch}
        readOnly={readOnly}
        statuses={statuses}
        initialViewport={initialViewport}
      />
      <output data-testid="past">{String(state.past.length)}</output>
      <output data-testid="selected">{state.selection.nodeIds.join(',')}</output>
      <output data-testid="nodes">{state.doc.body.nodes.map((node) => node.id).join(',')}</output>
      <output data-testid="actions">
        {state.doc.body.nodes.map((node) => `${node.id}:${node.action ?? ''}`).join(',')}
      </output>
      <output data-testid="edges">
        {state.doc.body.edges
          .map((edge) => `${edge.from}->${edge.to ?? 'null'}${edge.when ? `?${edge.when}` : ''}`)
          .join(',')}
      </output>
      <output data-testid="edges-selected">{state.selection.edgeIndexes.join(',')}</output>
      <output data-testid="pos-a">
        {`${String(state.doc.positions.a?.x ?? '')},${String(state.doc.positions.a?.y ?? '')}`}
      </output>
    </I18nProvider>
  );
}

function renderCanvas(props: HarnessProps) {
  const view = render(<Harness {...props} />);
  stubRect(screen.getByTestId('canvas'));
  return view;
}

it('keeps conditional completion visible even when the graph has one step', () => {
  renderCanvas({
    body: {
      schema_version: 1,
      start: 'a',
      nodes: [{ id: 'a', type: 'condition', name: 'Проверить условие' }],
      edges: [{ from: 'a', to: null, when: 'True' }],
    },
    readOnly: true,
  });
  expect(screen.getByText('Старт')).toBeInTheDocument();
  expect(screen.getByText('Финиш')).toBeInTheDocument();
});

it('marks only a leaf as finish, not a branch that still has a continuation', () => {
  renderCanvas({
    body: {
      schema_version: 1,
      start: 'a',
      nodes: [
        { id: 'a', type: 'action', name: 'Проверить' },
        { id: 'b', type: 'action', name: 'Продолжить' },
      ],
      edges: [
        { from: 'a', to: null },
        { from: 'a', to: 'b', when: 'True' },
        { from: 'b', to: null },
      ],
    },
    readOnly: true,
  });
  expect(screen.getByTestId('canvas-node-a')).not.toHaveTextContent('Финиш');
  expect(screen.getByTestId('canvas-node-b')).toHaveTextContent('Финиш');
  expect(screen.getByTestId('canvas-edge-finish-0')).toHaveTextContent('Финиш');
  expect(screen.queryByTestId('canvas-edge-finish-2')).toBeNull();
});

it.each([true, false])(
  'shows one step without boundary decorations (readOnly=%s), retaining its graph',
  (readOnly) => {
    renderCanvas({
      body: {
        schema_version: 1,
        start: 'a',
        nodes: [{ id: 'a', type: 'action', name: 'Выдать доступ' }],
        edges: [{ from: 'a', to: null }],
      },
      readOnly,
    });
    expect(screen.getByText('Выдать доступ')).toBeInTheDocument();
    expect(screen.queryByText('Старт')).not.toBeInTheDocument();
    expect(screen.queryByText('Финиш')).not.toBeInTheDocument();
    expect(screen.getByTestId('edges')).toHaveTextContent('a->null');
  },
);

/** Published canvas with node `a` selected at the identity viewport. */
function renderPublishedSelection(): HTMLElement {
  renderCanvas({
    body,
    readOnly: true,
    initialViewport: { x: 0, y: 0, zoom: 1 },
    selection: { nodeIds: ['a'], edgeIndexes: [] },
  });
  return screen.getByTestId('canvas');
}

/** Editable canvas with node `a` selected at the identity viewport. */
function renderSelectedCanvas(): void {
  renderCanvas({
    body,
    initialViewport: { x: 0, y: 0, zoom: 1 },
    selection: { nodeIds: ['a'], edgeIndexes: [] },
  });
}

function port(nodeId: string, kind: 'in' | 'out'): Element {
  const element = screen
    .getByTestId(`canvas-node-${nodeId}`)
    .querySelector(`[data-port="${kind}"]`);
  if (!element) throw new Error(`missing ${kind} port on ${nodeId}`);
  return element;
}

beforeEach(() => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe(): void {
        /* jsdom stub: the canvas keeps its fixed fallback box. */
      }
      unobserve(): void {
        /* jsdom stub */
      }
      disconnect(): void {
        /* jsdom stub */
      }
    },
  );
});

it('refits on inspector resize until the user pans, without editing the body', () => {
  let measure: ((width: number, height: number) => void) | undefined;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      callback: ResizeObserverCallback;
      constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
      }
      observe(target: Element): void {
        if (target.getAttribute('data-testid') === 'canvas')
          measure = (width, height) => {
            this.callback([{ contentRect: { width, height } } as ResizeObserverEntry], this);
          };
      }
      disconnect(): void {
        /* jsdom measurement stub has no resources. */
      }
      unobserve(): void {
        /* jsdom measurement stub tracks only the canvas. */
      }
    },
  );
  const long: ProcessBody = {
    schema_version: 1,
    start: 'a',
    nodes: ['a', 'b', 'c', 'd'].map((id, index) => ({
      id,
      type: 'set',
      values: {},
      ui: { x: 16 + index * 296, y: 16 },
    })),
    edges: [],
  };
  renderCanvas({ body: long, readOnly: true });
  if (!measure) throw new Error('Canvas measurement callback missing');
  act(() => {
    measure?.(1000, 400);
  });
  const canvas = screen.getByTestId('canvas');
  expect(canvas).toHaveAttribute('data-fitted', 'true');
  const plane = screen.getByTestId('canvas-node-a').parentElement;
  if (!plane) throw new Error('Canvas plane missing');
  const initial = plane.style.transform;
  const match = /^translate\(([^p]+)px, ([^p]+)px\) scale\(([^)]+)\)$/.exec(initial);
  if (!match) throw new Error('Unexpected viewport transform');
  const x = Number(match[1]);
  const y = Number(match[2]);
  const zoom = Number(match[3]);
  expect(zoom).toBeLessThan(1);
  for (const node of long.nodes) {
    if (!node.ui) throw new Error('Expected position fixture');
    expect(x + node.ui.x * zoom).toBeGreaterThanOrEqual(0);
    expect(x + (node.ui.x + 224) * zoom).toBeLessThanOrEqual(1000);
    expect(y + node.ui.y * zoom).toBeGreaterThanOrEqual(0);
    expect(y + (node.ui.y + 72) * zoom).toBeLessThanOrEqual(400);
  }
  fireEvent.click(screen.getByTestId('canvas-node-d'));
  act(() => {
    measure?.(700, 400);
  });
  const resized = plane.style.transform;
  expect(resized).not.toBe(initial);
  pointer('pointerdown', canvas, { button: 1, clientX: 400, clientY: 200 });
  pointer('pointermove', window, { clientX: 460, clientY: 220 });
  pointer('pointerup', window, { clientX: 460, clientY: 220 });
  const panned = plane.style.transform;
  expect(panned).not.toBe(resized);
  act(() => {
    measure?.(1200, 400);
  });
  expect(plane.style.transform).toBe(panned);
  expect(screen.getByTestId('past')).toHaveTextContent('0');
  expect(screen.getByTestId('pos-a')).toHaveTextContent('16,16');
});

describe('canvas node drag', () => {
  it.each(['Shift', 'Control', 'Meta'])('preserves %s mouse selection', async (modifier) => {
    const user = userEvent.setup();
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    await user.click(screen.getByTestId('canvas-node-a'));
    await user.keyboard(`{${modifier}>}`);
    await user.click(screen.getByTestId('canvas-node-b'));
    await user.keyboard(`{/${modifier}}`);
    expect(screen.getByTestId('selected')).toHaveTextContent('a,b');
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });

  it('produces one undo step and divides the screen delta by zoom', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 2 } });

    pointer('pointerdown', screen.getByTestId('canvas-node-a'), { clientX: 32, clientY: 32 });
    pointer('pointermove', window, { clientX: 48, clientY: 32 });
    pointer('pointermove', window, { clientX: 48, clientY: 48 });
    pointer('pointerup', window, { clientX: 48, clientY: 48 });

    expect(screen.getByTestId('past').textContent).toBe('1');
    expect(screen.getByTestId('pos-a').textContent).toBe('24,24');
  });
});

describe('canvas multi-touch', () => {
  const touch = (type: string, target: Element | Window, id: number, x: number, y = 100) => {
    pointer(type, target, { pointerId: id, pointerType: 'touch', clientX: x, clientY: y });
  };

  it('pinches around the midpoint and resumes one-finger pan without changing the graph', () => {
    const canvas = renderPublishedSelection();
    touch('pointerdown', canvas, 1, 100);
    touch('pointerdown', canvas, 2, 200);
    touch('pointermove', window, 1, 50);
    touch('pointermove', window, 2, 250);
    expect(canvas.firstElementChild).toHaveStyle({
      transform: 'translate(-150px, -100px) scale(2)',
    });
    touch('pointerup', window, 2, 250);
    touch('pointermove', window, 1, 70, 120);
    expect(canvas.firstElementChild).toHaveStyle({
      transform: 'translate(-130px, -80px) scale(2)',
    });
    touch('pointerup', window, 1, 70, 120);
    expect(screen.getByTestId('selected')).toHaveTextContent('a');
    expect(screen.getByTestId('pos-a')).toHaveTextContent('16,16');
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });

  it('takes over a touch that began on an editable node without dragging that node', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    const canvas = screen.getByTestId('canvas');
    touch('pointerdown', screen.getByTestId('canvas-node-a'), 1, 100);
    touch('pointerdown', canvas, 2, 200);
    touch('pointermove', window, 1, 50);
    touch('pointermove', window, 2, 250);
    touch('pointerup', window, 1, 50);
    touch('pointerup', window, 2, 250);
    expect(canvas.firstElementChild).toHaveStyle({
      transform: 'translate(-150px, -100px) scale(2)',
    });
    expect(screen.getByTestId('pos-a')).toHaveTextContent('16,16');
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });

  it('ignores a third touch and a foreign release, then clears a cancelled pinch', () => {
    renderCanvas({ body, readOnly: true, initialViewport: { x: 0, y: 0, zoom: 1 } });
    const canvas = screen.getByTestId('canvas');
    touch('pointerdown', canvas, 1, 100);
    touch('pointerdown', canvas, 2, 200);
    touch('pointerdown', canvas, 3, 300);
    touch('pointermove', window, 3, 700);
    touch('pointerup', window, 3, 700);
    expect(canvas.firstElementChild).toHaveStyle({ transform: 'translate(0px, 0px) scale(1)' });
    touch('pointermove', window, 2, 250);
    expect(canvas.firstElementChild).toHaveStyle({
      transform: 'translate(-50px, -50px) scale(1.5)',
    });
    touch('pointercancel', window, 1, 100);
    touch('pointermove', window, 2, 300);
    expect(canvas.firstElementChild).toHaveStyle({
      transform: 'translate(-50px, -50px) scale(1.5)',
    });
    expect(canvas).not.toHaveClass('cursor-grabbing');
  });

  it('cancels an in-flight edge connection when its touch becomes a pinch', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    const canvas = screen.getByTestId('canvas');
    touch('pointerdown', port('a', 'out'), 1, 100);
    expect(screen.getByTestId('canvas-pending-edge')).toBeInTheDocument();
    touch('pointerdown', canvas, 2, 200);
    expect(screen.queryByTestId('canvas-pending-edge')).not.toBeInTheDocument();
    touch('pointermove', window, 2, 250);
    touch('pointerup', port('b', 'in'), 1, 100);
    touch('pointerup', window, 2, 250);
    expect(screen.getByTestId('edges')).toBeEmptyDOMElement();
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });

  it('keeps zero-distance contacts finite and ends the camera gesture on blur', () => {
    renderCanvas({ body, readOnly: true, initialViewport: { x: 0, y: 0, zoom: 1 } });
    const canvas = screen.getByTestId('canvas');
    touch('pointerdown', canvas, 1, 100);
    touch('pointerdown', canvas, 2, 100);
    touch('pointermove', window, 2, 200);
    expect(canvas.firstElementChild).toHaveStyle({ transform: 'translate(50px, 0px) scale(1)' });
    fireEvent(window, new Event('blur'));
    touch('pointermove', window, 1, 50);
    touch('pointermove', window, 2, 300);
    expect(canvas.firstElementChild).toHaveStyle({ transform: 'translate(50px, 0px) scale(1)' });
    expect(canvas).not.toHaveClass('cursor-grabbing');
  });

  it('does not count the inline edge editor as a camera contact', () => {
    renderCanvas({ body: bodyWithEdge('true'), initialViewport: { x: 0, y: 0, zoom: 1 } });
    fireEvent.click(screen.getByTestId('canvas-edge-label-0'));
    const input = screen.getByTestId('edge-when-input');
    const canvas = screen.getByTestId('canvas');
    touch('pointerdown', input, 1, 100);
    touch('pointerdown', canvas, 2, 200);
    touch('pointermove', window, 2, 250);
    touch('pointerup', window, 2, 250);
    touch('pointerup', input, 1, 100);
    expect(canvas.firstElementChild).toHaveStyle({ transform: 'translate(50px, 0px) scale(1)' });
    expect(input).toHaveValue('true');
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });
});

describe('pointer ownership', () => {
  it('does not let a different pointer move or release a node drag', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    pointer('pointerdown', screen.getByTestId('canvas-node-a'), { clientX: 16, clientY: 16 });
    pointer('pointermove', window, { pointerId: 2, clientX: 160, clientY: 160 });
    pointer('pointerup', window, { pointerId: 2 });
    expect(screen.getByTestId('pos-a')).toHaveTextContent('16,16');
    pointer('pointermove', window, { clientX: 24, clientY: 24 });
    pointer('pointerup', window);
    expect(screen.getByTestId('pos-a')).toHaveTextContent('24,24');
    expect(screen.getByTestId('past')).toHaveTextContent('1');
  });

  it('connects ports only on release by the pointer that began the edge', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    pointer('pointerdown', port('a', 'out'));
    pointer('pointerup', port('b', 'in'), { pointerId: 2 });
    expect(screen.getByTestId('edges')).toBeEmptyDOMElement();
    expect(screen.getByTestId('canvas-pending-edge')).toBeInTheDocument();
    pointer('pointerup', port('b', 'in'));
    expect(screen.getByTestId('edges')).toHaveTextContent('a->b');
  });

  it('keeps the marquee owned until its starting pointer is released', () => {
    renderSelectedCanvas();
    pointer('pointerdown', screen.getByTestId('canvas'), { shiftKey: true });
    pointer('pointermove', window, { pointerId: 2, clientX: 600, clientY: 300 });
    pointer('pointerup', window, { pointerId: 2 });
    expect(screen.getByTestId('selected')).toHaveTextContent('a');
    expect(screen.getByTestId('canvas-marquee')).toHaveStyle({ width: '0px' });
    pointer('pointermove', window, { clientX: 400, clientY: 200 });
    pointer('pointerup', window);
    expect(screen.getByTestId('selected')).toHaveTextContent('a,b');
  });

  it('does not let a foreign pointer interrupt mouse panning', () => {
    renderCanvas({ body, readOnly: true, initialViewport: { x: 0, y: 0, zoom: 1 } });
    const canvas = screen.getByTestId('canvas');
    pointer('pointerdown', canvas, { clientX: 100, clientY: 100 });
    pointer('pointermove', window, { pointerId: 2, clientX: 800, clientY: 800 });
    pointer('pointerup', window, { pointerId: 2 });
    pointer('pointermove', window, { clientX: 150, clientY: 120 });
    pointer('pointerup', window);
    expect(canvas.firstElementChild).toHaveStyle({ transform: 'translate(50px, 20px) scale(1)' });
  });
});

describe('keyboard focus transitions', () => {
  it('recovers keyboard navigation after deleting its focused node', async () => {
    const third: ProcessBody = {
      ...body,
      nodes: [...body.nodes, { id: 'c', type: 'set', values: {}, ui: { x: 608, y: 16 } }],
    };
    renderCanvas({ body: third, initialViewport: { x: 0, y: 0, zoom: 1 } });
    screen.getByTestId('canvas-node-a').focus();
    await userEvent.keyboard('{ArrowRight}{Enter}{Delete}');
    expect(screen.queryByTestId('canvas-node-b')).not.toBeInTheDocument();
    expect(screen.getByTestId('canvas-node-a')).toHaveAttribute('tabindex', '0');
    screen.getByTestId('canvas').focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(screen.getByTestId('canvas-node-c')).toHaveFocus();
    expect(screen.getByTestId('past')).toHaveTextContent('1');
  });

  it('centers an off-viewport arrow target before focusing it', async () => {
    const distant: ProcessBody = {
      ...body,
      nodes: body.nodes.map((node) =>
        node.id === 'b' ? { ...node, ui: { x: 2400, y: 16 } } : node,
      ),
    };
    renderCanvas({ body: distant, readOnly: true, initialViewport: { x: 0, y: 0, zoom: 1 } });
    expect(screen.queryByTestId('canvas-node-b')).not.toBeInTheDocument();
    const canvas = screen.getByTestId('canvas');
    const before = (canvas.firstElementChild as HTMLElement).style.transform;
    screen.getByTestId('canvas-node-a').focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(screen.getByTestId('canvas-node-b')).toHaveFocus();
    expect((canvas.firstElementChild as HTMLElement).style.transform).not.toBe(before);
    const transform = /translate\(([-\d.]+)px, ([-\d.]+)px\) scale\(([\d.]+)\)/.exec(
      (canvas.firstElementChild as HTMLElement).style.transform,
    );
    const centerX = 2512 * Number(transform?.[3]) + Number(transform?.[1]);
    const centerY = 52 * Number(transform?.[3]) + Number(transform?.[2]);
    expect(centerX).toBeGreaterThan(0);
    expect(centerX).toBeLessThan(800);
    expect(centerY).toBeGreaterThan(0);
    expect(centerY).toBeLessThan(600);
    // Pan away while the keyboard target is not selected: retaining only
    // selected nodes would unmount it and lose its DOM focus.
    pointer('pointerdown', canvas, { clientX: 0, clientY: 0 });
    pointer('pointermove', window, { clientX: 2400, clientY: 0 });
    pointer('pointerup', window, { clientX: 2400, clientY: 0 });
    expect(screen.getByTestId('canvas-node-b')).toHaveFocus();
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });

  it('returns to the opener on Escape without moving the selection or editing a step', async () => {
    renderCanvas({ body, selection: { nodeIds: ['a'], edgeIndexes: [] } });
    const opener = screen.getByTestId('canvas-node-a');
    opener.focus();
    for (const keys of ['{Escape}', '{Tab}{Escape}']) {
      await userEvent.keyboard('{Control>}f{/Control}');
      expect(screen.getByTestId('graph-search-input')).toHaveFocus();
      await userEvent.keyboard(keys);
      expect(opener).toHaveFocus();
      expect(opener).toHaveAttribute('aria-pressed', 'true');
    }
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });

  it('restores node focus after search selection, including the same target twice', async () => {
    renderCanvas({ body, readOnly: true, initialViewport: { x: 0, y: 0, zoom: 1 } });
    screen.getByTestId('canvas-node-a').focus();
    for (const target of ['b', 'b', 'a']) {
      await userEvent.keyboard('{Control>}f{/Control}');
      const search = screen.getByTestId('graph-search-input');
      await userEvent.clear(search);
      await userEvent.type(search, target);
      await userEvent.keyboard('{Enter}');
      expect(screen.queryByTestId('graph-search-input')).not.toBeInTheDocument();
      expect(screen.getByTestId(`canvas-node-${target}`)).toHaveFocus();
    }
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });
});

describe('canvas connect by port drag', () => {
  it('draws a pending line and connects output to input', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });

    pointer('pointerdown', port('a', 'out'), { clientX: 242, clientY: 52 });
    pointer('pointermove', window, { clientX: 290, clientY: 52 });
    expect(screen.getByTestId('canvas-pending-edge')).toBeInTheDocument();

    pointer('pointerup', port('b', 'in'), { clientX: 312, clientY: 52 });
    expect(screen.getByTestId('edges').textContent).toBe('a->b');
    expect(screen.queryByTestId('canvas-pending-edge')).toBeNull();
  });
});

describe('refused connections speak', () => {
  it('names the reason when the same connection is drawn twice', () => {
    toasts.error.mockClear();
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });

    const drawEdge = () => {
      pointer('pointerdown', port('a', 'out'), { clientX: 242, clientY: 52 });
      pointer('pointerup', port('b', 'in'), { clientX: 312, clientY: 52 });
    };

    drawEdge();
    expect(screen.getByTestId('edges').textContent).toBe('a->b');
    expect(toasts.error).not.toHaveBeenCalled();

    drawEdge();
    expect(screen.getByTestId('edges').textContent).toBe('a->b');
    expect(toasts.error).toHaveBeenCalledWith('Такая связь уже есть');
  });
});

describe('canvas marquee selection', () => {
  it('selects every node the Shift-drag rectangle touches', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });

    pointer('pointerdown', screen.getByTestId('canvas'), {
      clientX: 0,
      clientY: 0,
      shiftKey: true,
    });
    pointer('pointermove', window, { clientX: 400, clientY: 200 });
    pointer('pointerup', window, { clientX: 400, clientY: 200 });

    expect(screen.getByTestId('selected').textContent).toBe('a,b');
    expect(screen.getByTestId('past').textContent).toBe('0');
  });
});

describe('canvas pan', () => {
  it('owns touch gestures and pans a published graph without mutating or deselecting it', () => {
    const canvas = renderPublishedSelection();
    expect(canvas).toHaveClass('touch-none');
    pointer('pointerdown', canvas, { clientX: 100, clientY: 100 });
    pointer('pointermove', window, { clientX: 160, clientY: 120 });
    pointer('pointerup', window, { clientX: 160, clientY: 120 });
    expect(canvas.style.backgroundPosition).toBe('60px 20px');
    expect(screen.getByTestId('selected')).toHaveTextContent('a');
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });
  it('pans the viewport on a plain blank drag instead of starting a marquee', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    const canvas = screen.getByTestId('canvas');

    pointer('pointerdown', canvas, { clientX: 100, clientY: 100 });
    pointer('pointermove', window, { clientX: 160, clientY: 120 });
    pointer('pointerup', window, { clientX: 160, clientY: 120 });

    expect(screen.queryByTestId('canvas-marquee')).toBeNull();
    expect(canvas.style.backgroundPosition).toBe('60px 20px');
    expect(screen.getByTestId('past').textContent).toBe('0');
  });

  it('clears the selection on a plain blank click', () => {
    renderSelectedCanvas();

    pointer('pointerdown', screen.getByTestId('canvas'), { clientX: 100, clientY: 100 });
    pointer('pointerup', window, { clientX: 100, clientY: 100 });

    expect(screen.getByTestId('selected').textContent).toBe('');
  });
});

describe('canvas keyboard', () => {
  it('nudges the selection by a grid step, deletes and undoes', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    const canvas = screen.getByTestId('canvas');

    pointer('pointerdown', screen.getByTestId('canvas-node-a'), { clientX: 16, clientY: 16 });
    pointer('pointerup', window, {});

    fireEvent.keyDown(canvas, { key: 'ArrowRight', ctrlKey: true });
    expect(screen.getByTestId('pos-a').textContent).toBe('24,16');
    expect(screen.getByTestId('past').textContent).toBe('1');

    fireEvent.keyDown(canvas, { key: 'Delete' });
    expect(screen.getByTestId('nodes').textContent).toBe('b');

    fireEvent.keyDown(canvas, { key: 'z', ctrlKey: true });
    expect(screen.getByTestId('nodes').textContent).toBe('a,b');
  });

  it('roves focus by geometry with the arrow keys', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });
    expect(screen.getByTestId('canvas-node-a')).toHaveAttribute('tabindex', '0');

    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'ArrowRight' });
    expect(screen.getByTestId('canvas-node-b')).toHaveAttribute('tabindex', '0');
    expect(screen.getByTestId('canvas-node-a')).toHaveAttribute('tabindex', '-1');
  });
});

describe('canvas read-only', () => {
  it('blocks mutation, allows inspection and still renders run statuses as text', () => {
    renderCanvas({
      body,
      readOnly: true,
      statuses: { a: 'running' },
      initialViewport: { x: 0, y: 0, zoom: 1 },
    });

    expect(screen.getByText('выполняется')).toBeInTheDocument();

    const node = screen.getByTestId('canvas-node-a');
    pointer('pointerdown', node, { clientX: 16, clientY: 16 });
    pointer('pointerup', window, {});
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'Delete' });
    dropWithData(screen.getByTestId('canvas'), JSON.stringify({ kind: 'wait' }), 100, 100);

    // Осмотр разрешён: клик выделяет блок, настройки открываются.
    expect(screen.getByTestId('selected').textContent).toBe('a');
    // Изменения — нет: удаление, перетаскивание и добавление блоков заблокированы.
    expect(screen.getByTestId('nodes').textContent).toBe('a,b');
    expect(screen.getByTestId('past').textContent).toBe('0');
  });
});

describe('canvas culling', () => {
  const wide: ProcessBody = {
    schema_version: 1,
    start: 'a',
    nodes: [
      { id: 'a', type: 'action', ui: { x: 16, y: 16 } },
      { id: 'far', type: 'set', values: {}, ui: { x: 5000, y: 16 } },
    ],
    edges: [],
  };

  it('drops an off-screen node but keeps it when selected', () => {
    const first = renderCanvas({ body: wide, initialViewport: { x: 0, y: 0, zoom: 1 } });
    expect(screen.queryByTestId('canvas-node-far')).toBeNull();
    first.unmount();

    renderCanvas({
      body: wide,
      initialViewport: { x: 0, y: 0, zoom: 1 },
      selection: { nodeIds: ['far'], edgeIndexes: [] },
    });
    expect(screen.getByTestId('canvas-node-far')).toBeInTheDocument();
  });
});

describe('canvas palette drop', () => {
  it('adds a node of the dropped kind at the drop point', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });

    dropWithData(screen.getByTestId('canvas'), JSON.stringify({ kind: 'wait' }), 100, 100);

    expect(screen.getByTestId('nodes').textContent).toBe('a,b,wait_1');
    expect(screen.getByTestId('past').textContent).toBe('1');
    expect(screen.getByTestId('pos-a').textContent).toBe('16,16');
  });

  it('preserves action payloads and supports parallel drop, card connect drop, and edge split drop', () => {
    renderCanvas({ body: bodyWithEdge(), initialViewport: { x: 0, y: 0, zoom: 1 } });

    dropWithData(
      screen.getByTestId('canvas'),
      JSON.stringify({ kind: 'action', action: 'directory.ldap.create_user' }),
      120,
      120,
    );
    expect(screen.getByTestId('actions').textContent).toContain(
      'action_1:directory.ldap.create_user',
    );

    dropWithData(
      screen.getByTestId('canvas-edge-hit-0'),
      JSON.stringify({ kind: 'parallel' }),
      160,
      48,
    );
    expect(screen.getByTestId('edges').textContent).toContain('a->parallel_1,parallel_1->b');
  });
});

describe('canvas edge selection', () => {
  it('selects an edge through a wide invisible hit area', () => {
    renderCanvas({ body: bodyWithEdge(), initialViewport: { x: 0, y: 0, zoom: 1 } });

    const hit = screen.getByTestId('canvas-edge-hit-0');
    pointer('pointerdown', hit, { clientX: 160, clientY: 52 });

    expect(screen.getByTestId('edges-selected').textContent).toBe('0');
  });
});

describe('canvas edge label', () => {
  it('keeps the original predicate on cancel and exposes it for inspection in read-only mode', async () => {
    const when = "steps.confirm.output.confirm == true and form.field == 'telephone_numbers'";
    const view = renderCanvas({ body: bodyWithEdge(when) });
    const label = screen.getByTestId('canvas-edge-label-0');
    expect(label).toHaveTextContent('telephone_numbers');
    expect(label).toHaveAccessibleName(when);
    label.focus();
    await userEvent.keyboard('{Enter}');
    const input = screen.getByTestId('edge-when-input');
    expect(input).toHaveValue(when);
    fireEvent.change(input, { target: { value: 'discard' } });
    await userEvent.keyboard('{Escape}');
    expect(screen.getByTestId('canvas-edge-label-0')).toHaveFocus();
    expect(screen.getByTestId('past')).toHaveTextContent('0');
    view.unmount();
    renderCanvas({ body: bodyWithEdge(when), readOnly: true });
    await userEvent.click(screen.getByTestId('canvas-edge-label-0'));
    expect(screen.queryByTestId('edge-when-input')).not.toBeInTheDocument();
    expect(screen.getByTestId('edges-selected')).toHaveTextContent('0');
    expect(screen.getByTestId('past')).toHaveTextContent('0');
  });

  it('edits the when condition inline', async () => {
    renderCanvas({ body: bodyWithEdge('approved'), initialViewport: { x: 0, y: 0, zoom: 1 } });

    await userEvent.dblClick(screen.getByTestId('canvas-edge-label-0'));
    const input = screen.getByTestId('edge-when-input');
    fireEvent.change(input, { target: { value: 'rejected' } });
    fireEvent.keyDown(input, { key: 'Enter' });

    expect(screen.getByTestId('edges').textContent).toBe('a->b?rejected');
  });
});

describe('canvas search', () => {
  it.each([false, true])('focuses search opened from Tools (readOnly=%s)', async (readOnly) => {
    renderCanvas({ body, readOnly, initialViewport: { x: 0, y: 0, zoom: 1 } });
    await userEvent.click(screen.getByRole('button', { name: 'Инструменты' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Поиск по блокам' }));
    const input = await screen.findByTestId('graph-search-input');
    expect(input).toHaveFocus();
    await userEvent.keyboard('b');
    expect(input).toHaveValue('b');
    expect(screen.getByTestId('graph-search-result-b')).toBeVisible();
    expect(screen.queryByTestId('graph-search-result-a')).not.toBeInTheDocument();
  });

  it('opens with Ctrl+F and selects the chosen node', () => {
    renderCanvas({ body, initialViewport: { x: 0, y: 0, zoom: 1 } });

    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'f', ctrlKey: true });
    const list = screen.getByTestId('graph-search');
    fireEvent.click(within(list).getByTestId('graph-search-result-b'));

    expect(screen.getByTestId('selected').textContent).toBe('b');
  });
});

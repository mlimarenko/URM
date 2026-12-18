import type { LaunchForm, ProcessBody, ProcessNode, ProcessNotificationRule } from '@/api';
import { formDraftFromSchema, formSchemaFromDraft } from '@/components/forms/form-editor-model';
import { layoutBody } from './auto-layout';
import { bodyToDoc } from './body-layout';
import { deleteSelection } from './selection';
import {
  GRID,
  emptySelection,
  type CanvasDoc,
  type Point,
  type ProcessEdge,
  type ProcessNodeType,
  type ReorderDirection,
  type Selection,
} from './types';

/** Undo depth, matching the builder's gesture-granular history. */
export const HISTORY_LIMIT = 50;

export interface EditorState {
  doc: CanvasDoc;
  selection: Selection;
  /** Oldest first, newest last; at most `HISTORY_LIMIT` entries. */
  past: { doc: CanvasDoc; selection: Selection }[];
  future: { doc: CanvasDoc; selection: Selection }[];
  /**
   * Token of an in-flight coalesced edit. Successive edits under the same key
   * share one undo step; `null` means the next edit starts a fresh step.
   */
  coalesceKey: string | null;
}

export type EditorAction =
  | { type: 'reset'; body: ProcessBody }
  | {
      type: 'moveNodes';
      ids: string[];
      dx: number;
      dy: number;
      phase: 'begin' | 'update' | 'end';
      origin?: Record<string, Point>;
    }
  | {
      type: 'addNode';
      kind: ProcessNodeType;
      at?: Point;
      origin?: Record<string, Point>;
      /** Action name for an `action` block filled in by the palette. */
      action?: string;
      /** Insert right after this node in `nodes` order; `null`/absent appends. */
      after?: string | null;
      /** Automatically connect `connectFrom -> newNode` when dropping onto a node card. */
      connectFrom?: string | undefined;
      /** Split edge `edges[insertOnEdge]` (`from -> to`) into `from -> new -> to`. */
      insertOnEdge?: number | undefined;
    }
  | {
      type: 'updateNode';
      id: string;
      patch: Omit<Partial<ProcessNode>, 'timeout' | 'id'> & { timeout?: string | undefined };
      coalesceKey?: string;
    }
  | { type: 'applyRenamedBody'; id: string; nextId: string; body: ProcessBody }
  | { type: 'setStart'; id: string }
  | { type: 'setLaunchForm'; form: LaunchForm }
  | { type: 'setNotifications'; rules: ProcessNotificationRule[] }
  | {
      type: 'setExports';
      outputs: NonNullable<ProcessBody['outputs']>;
      schema: NonNullable<ProcessBody['outputs_schema']>;
    }
  | { type: 'reorderNode'; id: string; direction: ReorderDirection }
  | { type: 'connect'; from: string; to: string | null }
  | { type: 'setEdgeTarget'; index: number; to: string | null }
  | { type: 'reorderEdge'; index: number; direction: ReorderDirection }
  | { type: 'disconnect'; index: number }
  | { type: 'setEdgeWhen'; index: number; when: string | undefined; coalesceKey?: string }
  | { type: 'setSelection'; selection: Selection }
  | { type: 'deleteSelection' }
  | { type: 'autoLayout' }
  | { type: 'undo' }
  | { type: 'redo' };

export function initialEditorState(body: ProcessBody): EditorState {
  return {
    doc: bodyToDoc(body),
    selection: emptySelection(),
    past: [],
    future: [],
    coalesceKey: null,
  };
}

/** Почему связь `from → to` недопустима; `null` — можно соединять. */
export function connectRefusal(
  body: ProcessBody,
  from: string,
  to: string | null,
): 'self' | 'unknown' | 'duplicate' | null {
  if (from === to) return 'self';
  const ids = new Set(body.nodes.map((node) => node.id));
  if (!ids.has(from) || (to !== null && !ids.has(to))) return 'unknown';
  const duplicate = body.edges.some((edge) => edge.from === from && edge.to === to);
  return duplicate ? 'duplicate' : null;
}

export function snapToGrid(value: number): number {
  return Math.round(value / GRID) * GRID;
}

function snapPoint(point: Point): Point {
  return { x: snapToGrid(point.x), y: snapToGrid(point.y) };
}

export function canUndo(state: EditorState): boolean {
  return state.past.length > 0;
}

export function canRedo(state: EditorState): boolean {
  return state.future.length > 0;
}

export function createStarterNode(name: string, note: string): ProcessNode {
  return { id: 'start', name, type: 'set', values: { note } };
}

/** First unused `<kind>_<n>` id. */
function nextNodeId(nodes: readonly ProcessNode[], kind: string): string {
  const ids = new Set(nodes.map((node) => node.id));
  let counter = 1;
  while (ids.has(`${kind}_${String(counter)}`)) counter += 1;
  return `${kind}_${String(counter)}`;
}

function pushPast(
  past: EditorState['past'],
  state: Pick<EditorState, 'doc' | 'selection'>,
): EditorState['past'] {
  return [...past.slice(-(HISTORY_LIMIT - 1)), { doc: state.doc, selection: state.selection }];
}

function pruneSelection(selection: Selection, doc: CanvasDoc): Selection {
  const ids = new Set(doc.body.nodes.map((node) => node.id));
  return {
    nodeIds: selection.nodeIds.filter((id) => ids.has(id)),
    edgeIndexes: selection.edgeIndexes.filter(
      (index) => index >= 0 && index < doc.body.edges.length,
    ),
  };
}

/**
 * Apply a new document. `key` is the coalescing token: `null` always commits a
 * new undo step, a non-null key commits only when it differs from the token of
 * the previous edit.
 */
function applyDoc(state: EditorState, doc: CanvasDoc, key: string | null): EditorState {
  const coalesced = key !== null && state.coalesceKey === key;
  const previous = state.doc.body;
  const structureChanged =
    previous.start !== doc.body.start ||
    previous.edges !== doc.body.edges ||
    previous.nodes !== doc.body.nodes;
  return {
    doc:
      doc.layout === 'auto' && structureChanged ? { ...doc, positions: layoutBody(doc.body) } : doc,
    selection: pruneSelection(state.selection, doc),
    past: coalesced ? state.past : pushPast(state.past, state),
    future: coalesced ? state.future : [],
    coalesceKey: key,
  };
}

function pickPositions(
  positions: Readonly<Record<string, Point>>,
  nodes: readonly ProcessNode[],
): Record<string, Point> {
  const result: Record<string, Point> = {};
  for (const node of nodes) {
    const point = positions[node.id];
    if (point) result[node.id] = point;
  }
  return result;
}

function moveNode(
  nodes: readonly ProcessNode[],
  index: number,
  direction: ReorderDirection,
): ProcessNode[] | null {
  const target = direction === 'up' ? index - 1 : index + 1;
  if (target < 0 || target >= nodes.length) return null;
  const moved = [...nodes];
  const [node] = moved.splice(index, 1);
  if (node === undefined) return null;
  moved.splice(target, 0, node);
  return moved;
}

type EditorActionType = EditorAction['type'];
type ActionOf<K extends EditorActionType> = Extract<EditorAction, { type: K }>;

function reduceMoveNodes(state: EditorState, action: ActionOf<'moveNodes'>): EditorState {
  const positions = { ...(action.origin ?? state.doc.positions) };
  for (const id of action.ids) {
    const point = positions[id];
    if (!point) continue;
    positions[id] = snapPoint({ x: point.x + action.dx, y: point.y + action.dy });
  }
  const doc: CanvasDoc = { body: state.doc.body, positions, layout: 'manual' };
  if (action.phase === 'end') return { ...state, doc, coalesceKey: null };
  return applyDoc(state, doc, 'move');
}

function reduceAddNode(state: EditorState, action: ActionOf<'addNode'>): EditorState {
  const id = nextNodeId(state.doc.body.nodes, action.kind);
  const node: ProcessNode =
    action.action === undefined
      ? { id, type: action.kind }
      : { id, type: action.kind, action: action.action };
  const nodes = [...state.doc.body.nodes];
  if (action.kind === 'form') {
    node.form = { kind: 'inline', schema: formSchemaFromDraft(formDraftFromSchema({ title: id })) };
  } else if (action.kind === 'join') {
    node.wait_for = 'all';
  }
  const edgeOrigin =
    action.insertOnEdge === undefined ? undefined : state.doc.body.edges[action.insertOnEdge]?.from;
  const anchorId = action.after ?? action.connectFrom ?? edgeOrigin;
  const anchor = anchorId == null ? -1 : nodes.findIndex((entry) => entry.id === anchorId);
  if (anchor >= 0) nodes.splice(anchor + 1, 0, node);
  else nodes.push(node);

  let edges = state.doc.body.edges;
  if (action.insertOnEdge !== undefined) {
    const targetEdge = edges[action.insertOnEdge];
    if (targetEdge) {
      edges = [
        ...edges.slice(0, action.insertOnEdge),
        {
          from: targetEdge.from,
          to: id,
          ...(targetEdge.when === undefined ? {} : { when: targetEdge.when }),
        },
        { from: id, to: targetEdge.to },
        ...edges.slice(action.insertOnEdge + 1),
      ];
    }
  } else if (
    action.connectFrom !== undefined &&
    nodes.some((entry) => entry.id === action.connectFrom)
  ) {
    const hasDefault = edges.some((edge) => edge.from === action.connectFrom && !edge.when);
    edges = [
      ...edges,
      { from: action.connectFrom, to: id, ...(hasDefault ? { when: 'False' } : {}) },
    ];
  }

  const positions = { ...(action.origin ?? state.doc.positions) };
  if (action.at) positions[id] = snapPoint(action.at);
  const projectPins = state.doc.layout === 'projected' && !action.origin;
  const next = applyDoc(
    state,
    {
      body: { ...state.doc.body, nodes, edges },
      positions,
      layout: projectPins ? 'projected' : action.at ? 'manual' : 'auto',
    },
    null,
  );
  return { ...next, selection: { nodeIds: [id], edgeIndexes: [] } };
}

function reduceRenameNode(state: EditorState, action: ActionOf<'applyRenamedBody'>): EditorState {
  const { id, nextId } = action;
  if (id === nextId) return state;
  if (!state.doc.body.nodes.some((node) => node.id === id)) return state;
  if (state.doc.body.nodes.some((node) => node.id === nextId)) return state;
  const positions: Record<string, Point> = {};
  for (const [key, point] of Object.entries(state.doc.positions)) {
    positions[key === id ? nextId : key] = point;
  }
  const next = applyDoc(state, { ...state.doc, body: action.body, positions }, null);
  return {
    ...next,
    selection: {
      nodeIds: state.selection.nodeIds.map((nodeId) => (nodeId === id ? nextId : nodeId)),
      edgeIndexes: state.selection.edgeIndexes,
    },
  };
}

function reduceSetStart(state: EditorState, action: ActionOf<'setStart'>): EditorState {
  if (!state.doc.body.nodes.some((node) => node.id === action.id)) return state;
  if (state.doc.body.start === action.id) return state;
  return applyDoc(state, { ...state.doc, body: { ...state.doc.body, start: action.id } }, null);
}

function reduceSetLaunchForm(state: EditorState, action: ActionOf<'setLaunchForm'>): EditorState {
  return applyDoc(
    state,
    { ...state.doc, body: { ...state.doc.body, launch_form: action.form } },
    null,
  );
}

function reduceSetNotifications(
  state: EditorState,
  action: ActionOf<'setNotifications'>,
): EditorState {
  const body = { ...state.doc.body };
  if (action.rules.length) body.notifications = action.rules;
  else delete body.notifications;
  return applyDoc(state, { ...state.doc, body }, null);
}

function reduceSetExports(state: EditorState, action: ActionOf<'setExports'>): EditorState {
  return applyDoc(
    state,
    {
      ...state.doc,
      body: { ...state.doc.body, outputs: action.outputs, outputs_schema: action.schema },
    },
    null,
  );
}

function reduceReorderNode(state: EditorState, action: ActionOf<'reorderNode'>): EditorState {
  const index = state.doc.body.nodes.findIndex((node) => node.id === action.id);
  if (index < 0) return state;
  const nodes = moveNode(state.doc.body.nodes, index, action.direction);
  if (nodes === null) return state;
  return applyDoc(state, { ...state.doc, body: { ...state.doc.body, nodes } }, null);
}

function reduceUpdateNode(state: EditorState, action: ActionOf<'updateNode'>): EditorState {
  if (!state.doc.body.nodes.some((node) => node.id === action.id)) return state;
  const nodes = state.doc.body.nodes.map((node) => {
    if (node.id !== action.id) return node;
    const { timeout, ...patch } = action.patch;
    const updated = { ...node, ...patch };
    updated.id = node.id; // Runtime callers cannot bypass the canonical rename transaction.
    if ('name' in action.patch && action.patch.name === undefined) delete updated.name;
    if ('timeout' in action.patch) {
      if (timeout === undefined) delete updated.timeout;
      else updated.timeout = timeout;
    }
    return updated;
  });
  return applyDoc(
    state,
    { ...state.doc, body: { ...state.doc.body, nodes } },
    action.coalesceKey ?? null,
  );
}

function reduceConnect(state: EditorState, action: ActionOf<'connect'>): EditorState {
  if (connectRefusal(state.doc.body, action.from, action.to) !== null) return state;
  const hasDefault = state.doc.body.edges.some((edge) => edge.from === action.from && !edge.when);
  const edge: ProcessEdge = {
    from: action.from,
    to: action.to,
    ...(hasDefault ? { when: 'False' } : {}),
  };
  return applyDoc(
    state,
    {
      ...state.doc,
      body: { ...state.doc.body, edges: [...state.doc.body.edges, edge] },
    },
    null,
  );
}

function reduceDisconnect(state: EditorState, action: ActionOf<'disconnect'>): EditorState {
  if (!state.doc.body.edges[action.index]) return state;
  const edges = state.doc.body.edges.filter((_edge, index) => index !== action.index);
  return applyDoc(state, { ...state.doc, body: { ...state.doc.body, edges } }, null);
}

function reduceSetEdgeTarget(state: EditorState, action: ActionOf<'setEdgeTarget'>): EditorState {
  const edge = state.doc.body.edges[action.index];
  if (!edge || (action.to !== null && !state.doc.body.nodes.some((node) => node.id === action.to)))
    return state;
  const edges = state.doc.body.edges.map((entry, index) =>
    index === action.index ? { ...entry, to: action.to } : entry,
  );
  return applyDoc(state, { ...state.doc, body: { ...state.doc.body, edges } }, null);
}

function reduceReorderEdge(state: EditorState, action: ActionOf<'reorderEdge'>): EditorState {
  const edge = state.doc.body.edges[action.index];
  if (!edge) return state;
  const siblings = state.doc.body.edges.flatMap((entry, index) =>
    entry.from === edge.from ? [index] : [],
  );
  const row = siblings.indexOf(action.index);
  const target = siblings[row + (action.direction === 'up' ? -1 : 1)];
  if (target === undefined) return state;
  const edges = [...state.doc.body.edges];
  const other = edges[target];
  if (!other) return state;
  edges[action.index] = other;
  edges[target] = edge;
  const next = applyDoc(state, { ...state.doc, body: { ...state.doc.body, edges } }, null);
  return {
    ...next,
    selection: {
      nodeIds: state.selection.nodeIds,
      edgeIndexes: state.selection.edgeIndexes.map((index) => {
        if (index === action.index) return target;
        if (index === target) return action.index;
        return index;
      }),
    },
  };
}

function reduceSetEdgeWhen(state: EditorState, action: ActionOf<'setEdgeWhen'>): EditorState {
  const edge = state.doc.body.edges[action.index];
  if (!edge) return state;
  if (
    !action.when &&
    state.doc.body.edges.some(
      (entry, index) => index !== action.index && entry.from === edge.from && !entry.when,
    )
  )
    return state;
  const updated: ProcessEdge =
    action.when === undefined
      ? { from: edge.from, to: edge.to }
      : { from: edge.from, to: edge.to, when: action.when };
  const edges = state.doc.body.edges.map((entry, index) =>
    index === action.index ? updated : entry,
  );
  return applyDoc(
    state,
    { ...state.doc, body: { ...state.doc.body, edges } },
    action.coalesceKey ?? null,
  );
}

function reduceSetSelection(state: EditorState, action: ActionOf<'setSelection'>): EditorState {
  return { ...state, selection: action.selection, coalesceKey: null };
}

function reduceDeleteSelection(state: EditorState): EditorState {
  const body = deleteSelection(state.doc.body, state.selection);
  if (body === state.doc.body) return state;
  const positions = pickPositions(state.doc.positions, body.nodes);
  const next = applyDoc(state, { ...state.doc, body, positions }, null);
  return { ...next, selection: emptySelection() };
}

function reduceAutoLayout(state: EditorState): EditorState {
  return applyDoc(
    state,
    { body: state.doc.body, positions: layoutBody(state.doc.body), layout: 'auto' },
    null,
  );
}

function reduceUndo(state: EditorState): EditorState {
  const previous = state.past.at(-1);
  if (!previous) return state;
  return {
    doc: previous.doc,
    selection: historySelection(state.selection, previous),
    past: state.past.slice(0, -1),
    future: [...state.future, { doc: state.doc, selection: state.selection }].slice(-HISTORY_LIMIT),
    coalesceKey: null,
  };
}

function reduceRedo(state: EditorState): EditorState {
  const next = state.future.at(-1);
  if (!next) return state;
  return {
    doc: next.doc,
    selection: historySelection(state.selection, next),
    past: pushPast(state.past, state),
    future: state.future.slice(0, -1),
    coalesceKey: null,
  };
}

function historySelection(current: Selection, entry: EditorState['past'][number]): Selection {
  const ids = new Set(entry.doc.body.nodes.map((node) => node.id));
  // Keep an explicitly dismissed inspector dismissed; remap selected renamed IDs.
  const selection = current.nodeIds.some((id) => !ids.has(id)) ? entry.selection : current;
  return pruneSelection(selection, entry.doc);
}

type EditorHandlerMap = {
  [K in EditorActionType]: (state: EditorState, action: ActionOf<K>) => EditorState;
};

const EDITOR_HANDLERS: EditorHandlerMap = {
  reset: (_state, action) => initialEditorState(action.body),
  moveNodes: reduceMoveNodes,
  addNode: reduceAddNode,
  applyRenamedBody: reduceRenameNode,
  setStart: reduceSetStart,
  setLaunchForm: reduceSetLaunchForm,
  setNotifications: reduceSetNotifications,
  setExports: reduceSetExports,
  reorderNode: reduceReorderNode,
  updateNode: reduceUpdateNode,
  connect: reduceConnect,
  disconnect: reduceDisconnect,
  setEdgeTarget: reduceSetEdgeTarget,
  reorderEdge: reduceReorderEdge,
  setEdgeWhen: reduceSetEdgeWhen,
  setSelection: reduceSetSelection,
  deleteSelection: reduceDeleteSelection,
  autoLayout: reduceAutoLayout,
  undo: reduceUndo,
  redo: reduceRedo,
};

/** Dispatch on the action discriminant; the mapped table keeps type and handler paired. */
function dispatchAction<K extends EditorActionType>(
  state: EditorState,
  action: ActionOf<K>,
): EditorState {
  const handler: (state: EditorState, action: ActionOf<K>) => EditorState =
    EDITOR_HANDLERS[action.type];
  return handler(state, action);
}

export function editorReducer(state: EditorState, action: EditorAction): EditorState {
  return dispatchAction(state, action);
}

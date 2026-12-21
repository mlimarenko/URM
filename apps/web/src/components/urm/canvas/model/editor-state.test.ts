import { describe, expect, it } from 'vitest';
import type { ProcessBody } from '@/api';
import { layoutBody } from './auto-layout';
import { displayPositions, docToBody } from './body-layout';
import {
  HISTORY_LIMIT,
  canUndo,
  connectRefusal,
  createStarterNode,
  editorReducer,
  initialEditorState,
  isStarterDraft,
  type EditorAction,
  type EditorState,
} from './editor-state';

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action', action: 'directory.create_user' },
    { id: 'b', type: 'action' },
    { id: 'c', type: 'set', values: {} },
  ],
  edges: [{ from: 'a', to: 'b' }],
};

function run(actions: EditorAction[], from: EditorState = initialEditorState(body)): EditorState {
  return actions.reduce(editorReducer, from);
}

function node(state: EditorState, id: string) {
  return state.doc.body.nodes.find((entry) => entry.id === id);
}

/** The undo/redo round trip every single history step must satisfy. */
function expectUndoRedo(changed: EditorState, initial: EditorState): void {
  const undone = editorReducer(changed, { type: 'undo' });
  expect(undone.doc).toEqual(initial.doc);
  expect(editorReducer(undone, { type: 'redo' }).doc).toEqual(changed.doc);
}

describe('process form history', () => {
  it('creates only new forms with a valid empty inline definition and reuses graph history', () => {
    const historical = {
      ...body,
      nodes: [...body.nodes, { id: 'historical', type: 'form' as const }],
    };
    const initial = initialEditorState(historical);
    const added = editorReducer(initial, { type: 'addNode', kind: 'form' });
    expect(node(added, 'historical')).toEqual({ id: 'historical', type: 'form' });
    expect(node(added, 'form_1')?.form).toEqual({
      kind: 'inline',
      schema: {
        type: 'object',
        title: 'form_1',
        properties: {},
        required: [],
        additionalProperties: false,
        'x-urm-order': [],
      },
    });
    expect(
      initialEditorState(JSON.parse(JSON.stringify(added.doc.body)) as ProcessBody).doc.body,
    ).toEqual(added.doc.body);
    const started = editorReducer(added, { type: 'setStart', id: 'form_1' });
    const connected = editorReducer(started, { type: 'connect', from: 'form_1', to: 'a' });
    expect(connected.doc.body.start).toBe('form_1');
    expect(connected.doc.body.edges).toContainEqual({ from: 'form_1', to: 'a' });
    const deleted = editorReducer(connected, { type: 'deleteSelection' });
    expect(node(deleted, 'form_1')).toBeUndefined();
    expect(editorReducer(deleted, { type: 'undo' }).doc).toEqual(connected.doc);
    expect(editorReducer(added, { type: 'undo' }).doc).toEqual(initial.doc);
  });
  it('applies a selected form in one undo step and clears timeout from serialized bodies', () => {
    const initial = initialEditorState({
      ...body,
      nodes: [...body.nodes, { id: 'f', type: 'form', timeout: 'PT1H' }],
    });
    const changed = editorReducer(initial, {
      type: 'updateNode',
      id: 'f',
      patch: { form: { kind: 'catalog', name: 'request' } },
    });
    expect(changed.past).toHaveLength(1);
    expect(changed.doc.body.nodes.slice(0, 3)).toEqual(body.nodes);
    expect(editorReducer(changed, { type: 'undo' }).doc).toEqual(initial.doc);
    const cleared = editorReducer(changed, {
      type: 'updateNode',
      id: 'f',
      patch: { timeout: undefined },
    });
    expect(node(cleared, 'f')).not.toHaveProperty('timeout');
    expect(JSON.parse(JSON.stringify(node(cleared, 'f')))).not.toHaveProperty('timeout');
  });
  it('undoes notification policy without changing the graph or launch form and retains it on reload', () => {
    const initial = initialEditorState({
      ...body,
      launch_form: { kind: 'inline', schema: { type: 'object' } },
    });
    const rules = [
      { id: 'done', event: 'run.succeeded' as const, subject: 'Done', body: 'Literal message' },
    ];
    const changed = editorReducer(initial, { type: 'setNotifications', rules });
    expect(changed.doc.body.notifications).toEqual(rules);
    expect(changed.doc.body.launch_form).toEqual(initial.doc.body.launch_form);
    expect(changed.doc.body.nodes).toEqual(initial.doc.body.nodes);
    expectUndoRedo(changed, initial);
    expect(initialEditorState(changed.doc.body).doc.body.notifications).toEqual(rules);
    const removed = editorReducer(changed, { type: 'setNotifications', rules: [] });
    expect(removed.doc.body).not.toHaveProperty('notifications');
  });
  it('undoes and redoes a form pin without changing graph nodes, edges or layout', () => {
    const initial = initialEditorState(body);
    const form = { kind: 'catalog' as const, name: 'request', version: 2 };
    const changed = editorReducer(initial, { type: 'setLaunchForm', form });
    expect(changed.doc.body.launch_form).toEqual(form);
    expect(changed.doc.body.nodes).toEqual(initial.doc.body.nodes);
    expect(changed.doc.body.edges).toEqual(initial.doc.body.edges);
    expectUndoRedo(changed, initial);
  });
});

describe('addNode', () => {
  it('appends and selects the new node', () => {
    const state = run([{ type: 'addNode', kind: 'wait' }]);

    expect(state.doc.body.nodes.map((entry) => entry.id)).toEqual(['a', 'b', 'c', 'wait_1']);
    expect(node(state, 'wait_1')?.type).toBe('wait');
    expect(state.selection.nodeIds).toEqual(['wait_1']);
    expect(state.past).toHaveLength(1);
  });

  it('inserts after the named node and fills the palette action', () => {
    const state = run([{ type: 'addNode', kind: 'action', action: 'mail.send', after: 'a' }]);

    expect(state.doc.body.nodes.map((entry) => entry.id)).toEqual(['a', 'action_1', 'b', 'c']);
    expect(node(state, 'action_1')?.action).toBe('mail.send');
    expect(state.selection.nodeIds).toEqual(['action_1']);
  });

  it('never reuses an existing generated id', () => {
    const state = run([
      { type: 'addNode', kind: 'wait' },
      { type: 'addNode', kind: 'wait' },
    ]);

    expect(state.doc.body.nodes.map((entry) => entry.id)).toEqual([
      'a',
      'b',
      'c',
      'wait_1',
      'wait_2',
    ]);
  });
});

describe('updateNode coalescing', () => {
  it('roundtrips names and undo/redo without modifying execution references', () => {
    const named = run([{ type: 'updateNode', id: 'a', patch: { name: 'Создать почту' } }]);
    expect(named.doc.body.start).toBe(body.start);
    expect(named.doc.body.edges).toEqual(body.edges);
    expect(named.doc.body.nodes.map((entry) => entry.id)).toEqual(['a', 'b', 'c']);
    const reload = initialEditorState(JSON.parse(JSON.stringify(named.doc.body)) as ProcessBody);
    expect(node(reload, 'a')?.name).toBe('Создать почту');
    const undone = editorReducer(named, { type: 'undo' });
    expect(node(undone, 'a')?.name).toBeUndefined();
    expect(node(editorReducer(undone, { type: 'redo' }), 'a')?.name).toBe('Создать почту');
    const cleared = editorReducer(named, {
      type: 'updateNode',
      id: 'a',
      patch: { name: undefined },
    });
    expect(node(cleared, 'a')).not.toHaveProperty('name');
  });

  it('folds a typing burst under one coalesce key into one undo step', () => {
    const first = run([
      { type: 'updateNode', id: 'a', patch: { inputs: { n: '1' } }, coalesceKey: 'a.inputs' },
      { type: 'updateNode', id: 'a', patch: { inputs: { n: '12' } }, coalesceKey: 'a.inputs' },
    ]);

    expect(first.past).toHaveLength(1);
    expect(node(first, 'a')?.inputs).toEqual({ n: '12' });

    const undone = editorReducer(first, { type: 'undo' });
    expect(node(undone, 'a')?.inputs).toBeUndefined();
  });

  it('starts a new undo step when the coalesce key changes', () => {
    const state = run([
      { type: 'updateNode', id: 'a', patch: { inputs: { n: '1' } }, coalesceKey: 'a.inputs' },
      { type: 'updateNode', id: 'a', patch: { on_fail: 'pause' }, coalesceKey: 'a.on_fail' },
    ]);

    expect(state.past).toHaveLength(2);
  });
});

describe('connect / disconnect', () => {
  it('orders guarded branches without changing their targets or default semantics', () => {
    const initial = initialEditorState({
      ...body,
      edges: [
        { from: 'a', to: 'b', when: 'form.count > 3' },
        { from: 'a', to: null, when: 'form.enabled == False' },
        { from: 'a', to: 'c' },
      ],
    });
    const reordered = editorReducer(initial, { type: 'reorderEdge', index: 1, direction: 'up' });
    expect(reordered.doc.body.edges).toEqual([
      initial.doc.body.edges[1],
      initial.doc.body.edges[0],
      initial.doc.body.edges[2],
    ]);
    expect(editorReducer(reordered, { type: 'undo' }).doc.body.edges).toEqual(
      initial.doc.body.edges,
    );
  });
  it('retains a null branch when an unrelated leaf is deleted', () => {
    const initial = initialEditorState({ ...body, edges: [{ from: 'a', to: null }] });
    const selected = editorReducer(initial, {
      type: 'setSelection',
      selection: { nodeIds: ['c'], edgeIndexes: [] },
    });
    expect(editorReducer(selected, { type: 'deleteSelection' }).doc.body.edges).toEqual([
      { from: 'a', to: null },
    ]);
  });
  it('connects terminal null, retains it through rename/layout/undo, and never duplicates defaults', () => {
    const leaf = initialEditorState({ ...body, edges: [] });
    const terminal = editorReducer(leaf, { type: 'connect', from: 'a', to: null });
    expect(terminal.doc.body.edges).toEqual([{ from: 'a', to: null }]);
    const branch = editorReducer(terminal, { type: 'connect', from: 'a', to: 'b' });
    expect(branch.doc.body.edges[1]).toEqual({ from: 'a', to: 'b', when: 'False' });
    expect(editorReducer(branch, { type: 'setEdgeWhen', index: 1, when: undefined })).toBe(branch);
    const renamed = editorReducer(branch, {
      type: 'applyRenamedBody',
      id: 'a',
      nextId: 'renamed',
      body: {
        ...branch.doc.body,
        start: 'renamed',
        nodes: [
          { ...branch.doc.body.nodes[0], id: 'renamed', type: 'action' },
          ...branch.doc.body.nodes.slice(1),
        ],
        edges: [
          { from: 'renamed', to: null },
          { from: 'renamed', to: 'b', when: 'False' },
        ],
      },
    });
    expect(renamed.doc.body.edges[0]).toEqual({ from: 'renamed', to: null });
    displayPositions(renamed.doc, new Map(), 300);
    expect(renamed.doc.body.edges).toEqual([
      { from: 'renamed', to: null },
      { from: 'renamed', to: 'b', when: 'False' },
    ]);
    expect(editorReducer(terminal, { type: 'undo' }).doc.body.edges).toEqual([]);
    const retargeted = editorReducer(terminal, { type: 'setEdgeTarget', index: 0, to: 'b' });
    expect(retargeted.doc.body.edges[0]?.to).toBe('b');
  });
  it('adds a valid edge exactly once and rejects duplicates and self-loops', () => {
    const connected = run([{ type: 'connect', from: 'a', to: 'c' }]);
    expect(connected.doc.body.edges).toEqual([
      { from: 'a', to: 'b' },
      { from: 'a', to: 'c', when: 'False' },
    ]);

    expect(run([{ type: 'connect', from: 'a', to: 'b' }]).doc.body.edges).toHaveLength(1);
    expect(run([{ type: 'connect', from: 'a', to: 'a' }]).doc.body.edges).toHaveLength(1);
    expect(run([{ type: 'connect', from: 'a', to: 'missing' }]).doc.body.edges).toHaveLength(1);
  });

  it('names why a connection is refused', () => {
    expect(connectRefusal(body, 'a', 'a')).toBe('self');
    expect(connectRefusal(body, 'a', 'b')).toBe('duplicate');
    expect(connectRefusal(body, 'a', 'c')).toBeNull();
    expect(connectRefusal(body, 'a', 'missing')).toBe('unknown');
  });

  it('disconnects by position', () => {
    const state = run([{ type: 'disconnect', index: 0 }]);
    expect(state.doc.body.edges).toEqual([]);
    expect(state.past).toHaveLength(1);
  });
});

describe('setEdgeWhen', () => {
  it('writes and removes the when key', () => {
    const withWhen = run([{ type: 'setEdgeWhen', index: 0, when: 'approved' }]);
    expect(withWhen.doc.body.edges[0]?.when).toBe('approved');

    const withoutWhen = editorReducer(withWhen, { type: 'setEdgeWhen', index: 0, when: undefined });
    expect('when' in (withoutWhen.doc.body.edges[0] ?? {})).toBe(false);
  });

  it('folds a typing burst under one coalesce key into one undo step', () => {
    const typed = run([
      { type: 'setEdgeWhen', index: 0, when: 'a', coalesceKey: 'edge-0.when' },
      { type: 'setEdgeWhen', index: 0, when: 'ab', coalesceKey: 'edge-0.when' },
    ]);
    expect(typed.doc.body.edges[0]?.when).toBe('ab');
    expect(typed.past).toHaveLength(1);
  });
});

const referenced: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action', action: 'directory.create_user' },
    {
      id: 'b',
      type: 'condition',
      until: '{{ steps.a.output.until }}',
      inputs: { dn: '{{ steps.a.output.dn }}', list: ['{{ steps.a.output.dn }}'] },
      values: { copied: '{{ steps.a.output.dn }}' },
    },
    { id: 'c', type: 'set', values: {} },
  ],
  edges: [
    { from: 'a', to: 'b' },
    { from: 'b', to: 'c', when: 'steps.a.output.dn != ""' },
  ],
};

describe('renameNode', () => {
  it('renames literal bracket access without changing quoted Jinja text', () => {
    const body: ProcessBody = {
      schema_version: 1,
      start: 'hyphen-id',
      nodes: [
        { id: 'hyphen-id', type: 'set' },
        {
          id: 'consumer',
          type: 'set',
          values: {
            binding: '{{ steps["hyphen-id"].output.value }}',
            literal: '{{ "steps.hyphen-id.output.value" }}',
          },
        },
      ],
      edges: [
        { from: 'hyphen-id', to: 'consumer' },
        { from: 'consumer', to: null },
      ],
    };
    const response: ProcessBody = {
      ...body,
      start: 'producer',
      nodes: [
        { id: 'producer', type: 'set' },
        {
          id: 'consumer',
          type: 'set',
          values: {
            binding: '{{ steps["producer"].output.value }}',
            literal: '{{ "steps.hyphen-id.output.value" }}',
          },
        },
      ],
      edges: [
        { from: 'producer', to: 'consumer' },
        { from: 'consumer', to: null },
      ],
    };
    const renamed = editorReducer(initialEditorState(body), {
      type: 'applyRenamedBody',
      id: 'hyphen-id',
      nextId: 'producer',
      body: response,
    });
    expect(renamed.doc.body.nodes[1]?.values).toEqual({
      binding: '{{ steps["producer"].output.value }}',
      literal: '{{ "steps.hyphen-id.output.value" }}',
    });
  });
  it('renames the node, its edges, start, position, selection and every steps reference', () => {
    const initial = initialEditorState(referenced);
    const selected = editorReducer(initial, {
      type: 'setSelection',
      selection: { nodeIds: ['a'], edgeIndexes: [] },
    });
    const response: ProcessBody = {
      ...referenced,
      start: 'created',
      nodes: [
        { id: 'created', type: 'action', action: 'directory.create_user' },
        {
          id: 'b',
          type: 'condition',
          until: '{{ steps.created.output.until }}',
          inputs: { dn: '{{ steps.created.output.dn }}', list: ['{{ steps.created.output.dn }}'] },
          values: { copied: '{{ steps.created.output.dn }}' },
        },
        { id: 'c', type: 'set', values: {} },
      ],
      edges: [
        { from: 'created', to: 'b' },
        { from: 'b', to: 'c', when: 'steps.created.output.dn != ""' },
      ],
    };
    const renamed = editorReducer(selected, {
      type: 'applyRenamedBody',
      id: 'a',
      nextId: 'created',
      body: response,
    });

    expect(renamed.doc.body.nodes.map((entry) => entry.id)).toEqual(['created', 'b', 'c']);
    expect(renamed.doc.body.edges).toEqual([
      { from: 'created', to: 'b' },
      { from: 'b', to: 'c', when: 'steps.created.output.dn != ""' },
    ]);
    const b = renamed.doc.body.nodes[1];
    expect(b?.until).toBe('{{ steps.created.output.until }}');
    expect(b?.inputs).toEqual({
      dn: '{{ steps.created.output.dn }}',
      list: ['{{ steps.created.output.dn }}'],
    });
    expect(b?.values).toEqual({ copied: '{{ steps.created.output.dn }}' });
    expect(renamed.doc.body.start).toBe('created');
    expect(renamed.selection.nodeIds).toEqual(['created']);
    expect(renamed.past).toHaveLength(1);
    const undone = editorReducer(renamed, { type: 'undo' });
    expect(undone.doc).toEqual(initial.doc);
    expect(undone.selection.nodeIds).toEqual(['a']);
    const redone = editorReducer(undone, { type: 'redo' });
    expect(redone.doc).toEqual(renamed.doc);
    expect(redone.selection.nodeIds).toEqual(['created']);
  });

  it('is one undo step and rewrites the start when the start node is renamed', () => {
    const started = editorReducer(initialEditorState(referenced), {
      type: 'setStart',
      id: 'c',
    });
    const renamed = editorReducer(started, {
      type: 'applyRenamedBody',
      id: 'c',
      nextId: 'finish',
      body: {
        ...referenced,
        start: 'finish',
        nodes: [...referenced.nodes.slice(0, 2), { id: 'finish', type: 'set', values: {} }],
        edges: [
          { from: 'a', to: 'b' },
          { from: 'b', to: 'finish', when: 'steps.a.output.dn != ""' },
        ],
      },
    });
    expect(renamed.doc.body.start).toBe('finish');

    const undone = editorReducer(renamed, { type: 'undo' });
    expect(undone.doc.body.start).toBe('c');
    expect(undone.doc.body.nodes.map((entry) => entry.id)).toEqual(['a', 'b', 'c']);
  });

  it('rejects an unknown id, an unchanged id and a taken id', () => {
    const base = initialEditorState(referenced);
    expect(
      editorReducer(base, { type: 'applyRenamedBody', id: 'x', nextId: 'y', body: referenced }),
    ).toBe(base);
    expect(
      editorReducer(base, { type: 'applyRenamedBody', id: 'a', nextId: 'a', body: referenced }),
    ).toBe(base);
    expect(
      editorReducer(base, { type: 'applyRenamedBody', id: 'a', nextId: 'b', body: referenced }),
    ).toBe(base);
  });
});

describe('setStart', () => {
  it('moves the start marker as one undo step', () => {
    const state = run([{ type: 'setStart', id: 'c' }]);
    expect(state.doc.body.start).toBe('c');
    expect(state.past).toHaveLength(1);
    expect(editorReducer(state, { type: 'undo' }).doc.body.start).toBe('a');
  });

  it('ignores an unknown id', () => {
    const base = initialEditorState(body);
    expect(editorReducer(base, { type: 'setStart', id: 'missing' })).toBe(base);
  });
});

describe('reorderNode', () => {
  it('moves a node one position in body order', () => {
    const up = run([{ type: 'reorderNode', id: 'c', direction: 'up' }]);
    expect(up.doc.body.nodes.map((entry) => entry.id)).toEqual(['a', 'c', 'b']);
    expect(up.past).toHaveLength(1);
  });

  it('does nothing at the edges of the list', () => {
    const base = initialEditorState(body);
    expect(editorReducer(base, { type: 'reorderNode', id: 'a', direction: 'up' })).toBe(base);
    expect(editorReducer(base, { type: 'reorderNode', id: 'c', direction: 'down' })).toBe(base);
    expect(editorReducer(base, { type: 'reorderNode', id: 'missing', direction: 'up' })).toBe(base);
  });
});

describe('deleteSelection', () => {
  it('removes selected nodes, their edges and reassigns the start', () => {
    const selected = editorReducer(initialEditorState(body), {
      type: 'setSelection',
      selection: { nodeIds: ['a'], edgeIndexes: [] },
    });
    const deleted = editorReducer(selected, { type: 'deleteSelection' });

    expect(deleted.doc.body.nodes.map((entry) => entry.id)).toEqual(['b', 'c']);
    expect(deleted.doc.body.edges).toEqual([]);
    expect(deleted.doc.body.start).toBe('b');
    expect(deleted.selection).toEqual({ nodeIds: [], edgeIndexes: [] });
  });
});

describe('automatic layout', () => {
  it('ignores stored positions without rewriting the body across edits and resize', () => {
    const saved = {
      ...body,
      nodes: body.nodes.map((node) => ({ ...node, ui: { x: 900, y: 900 } })),
    };
    const initial = initialEditorState(saved);
    expect(docToBody(initial.doc)).toEqual(saved);
    expect(displayPositions(initial.doc, new Map(), 300)).toEqual(
      layoutBody(saved, new Map(), 300),
    );
    const changed = editorReducer(initial, {
      type: 'addNode',
      kind: 'wait',
    });
    expect(changed.doc.body.nodes.slice(0, 3)).toEqual(saved.nodes);
    expect(changed.doc.body.nodes[3]?.ui).toBeUndefined();
    expect(docToBody(editorReducer(changed, { type: 'undo' }).doc)).toEqual(saved);
    expect(changed.doc.body.edges).toEqual(saved.edges);
  });
});

describe('history cap', () => {
  it('keeps at most HISTORY_LIMIT undo steps', () => {
    let state = initialEditorState(body);
    for (let index = 0; index < HISTORY_LIMIT + 10; index += 1) {
      state = editorReducer(state, { type: 'addNode', kind: 'set' });
    }

    expect(state.past).toHaveLength(HISTORY_LIMIT);
    expect(canUndo(state)).toBe(true);
  });
});

describe('isStarterDraft', () => {
  it('recognizes only the untouched one-block draft created for a new process', () => {
    const starter: ProcessBody = {
      schema_version: 1,
      start: 'start',
      nodes: [createStarterNode('Начальные значения', 'начало')],
      edges: [],
    };
    expect(isStarterDraft(starter)).toBe(true);
    expect(
      isStarterDraft({
        ...starter,
        nodes: [{ id: 'other', type: 'set', values: {} }],
        start: 'other',
      }),
    ).toBe(false);
    expect(isStarterDraft({ ...starter, edges: [{ from: 'start', to: null }] })).toBe(false);
    expect(
      isStarterDraft({
        ...starter,
        nodes: [...starter.nodes, { id: 'other', type: 'set', values: {} }],
      }),
    ).toBe(false);
  });
});

describe('parallel, join, connectFrom, and insertOnEdge', () => {
  it('adds join nodes with wait_for=all, wires connectFrom, and splits insertOnEdge', () => {
    const start: ProcessBody = {
      schema_version: 1,
      start: 'a',
      nodes: [
        { id: 'a', type: 'action', action: 'directory.create_user' },
        { id: 'b', type: 'set', values: {} },
      ],
      edges: [{ from: 'a', to: 'b', when: 'true' }],
    };
    const next = run(
      [
        { type: 'addNode', kind: 'parallel', insertOnEdge: 0 },
        { type: 'addNode', kind: 'join', connectFrom: 'b' },
      ],
      initialEditorState(start),
    );
    expect(next.doc.body.nodes.map((node) => [node.id, node.type, node.wait_for])).toEqual([
      ['a', 'action', undefined],
      ['parallel_1', 'parallel', undefined],
      ['b', 'set', undefined],
      ['join_1', 'join', 'all'],
    ]);
    expect(next.doc.body.edges).toEqual([
      { from: 'a', to: 'parallel_1', when: 'true' },
      { from: 'parallel_1', to: 'b' },
      { from: 'b', to: 'join_1' },
    ]);
  });
});

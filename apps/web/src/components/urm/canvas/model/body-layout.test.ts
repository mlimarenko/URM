import { describe, expect, it } from 'vitest';
import type { ProcessBody } from '@/api';
import { bodyToDoc, docToBody } from './body-layout';

const rich: ProcessBody = {
  schema_version: 1,
  start: 'create',
  nodes: [
    {
      id: 'create',
      type: 'action',
      action: 'directory.create_user',
      inputs: { login: '{{ form.login }}', count: 2 },
      on_fail: 'rollback',
      retry: { attempts: 2, backoff: '5s' },
    },
    {
      id: 'notify',
      type: 'approval',
      assignees: 'ops',
      timeout: 'PT1H',
      ui: { x: 512, y: 64 },
    },
    { id: 'done', type: 'set', values: {} },
  ],
  edges: [
    { from: 'create', to: 'notify' },
    { from: 'notify', to: 'done', when: 'approved' },
  ],
};

describe('body-layout', () => {
  it('takes positions from node.ui and fills missing ones from the layout', () => {
    const doc = bodyToDoc(rich);

    expect(doc.positions.notify).toEqual({ x: 512, y: 64 });
    expect(doc.positions.create).toBeDefined();
    expect(doc.positions.done).toBeDefined();
  });

  it('writes rounded ui back without changing node order or other keys', () => {
    const doc = bodyToDoc({
      schema_version: 1,
      start: 'a',
      nodes: [
        { id: 'a', type: 'action', action: 'x.y', inputs: { n: 1 }, ui: { x: 5.4, y: 9.6 } },
        { id: 'b', type: 'set', values: {} },
      ],
      edges: [{ from: 'a', to: 'b' }],
    });

    const result = docToBody(doc);

    expect(result.nodes.map((node) => node.id)).toEqual(['a', 'b']);
    expect(result.nodes[0]?.ui).toEqual({ x: 5, y: 10 });
    expect(result.nodes[0]?.action).toBe('x.y');
    expect(result.nodes[0]?.inputs).toEqual({ n: 1 });
    expect(result.nodes[1]?.type).toBe('set');
    expect(result.edges).toEqual([{ from: 'a', to: 'b' }]);
    expect(result.start).toBe('a');
    expect(result.schema_version).toBe(1);
  });

  it('round-trips a body preserving node order and every semantic key', () => {
    const result = docToBody(bodyToDoc(rich));
    const semanticKeys = [
      'id',
      'type',
      'action',
      'inputs',
      'on_fail',
      'retry',
      'assignees',
      'timeout',
    ] as const;

    expect(result.nodes.map((node) => node.id)).toEqual(rich.nodes.map((node) => node.id));
    expect(result.edges).toEqual(rich.edges);
    result.nodes.forEach((node, index) => {
      const source = rich.nodes[index];
      for (const key of semanticKeys) {
        expect(node[key]).toEqual(source?.[key]);
      }
    });
  });

  it('does not mutate the input body', () => {
    const before = JSON.stringify(rich);
    docToBody(bodyToDoc(rich));
    expect(JSON.stringify(rich)).toBe(before);
  });
});

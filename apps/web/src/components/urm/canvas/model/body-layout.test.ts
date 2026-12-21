import { describe, expect, it } from 'vitest';
import type { ProcessBody } from '@/api';
import { bodyToDoc, displayPositions, docToBody } from './body-layout';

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
  it('ignores stored coordinates for display and preserves them on serialization', () => {
    const doc = bodyToDoc(rich);
    const displayed = displayPositions(doc, new Map(), 300);
    expect(displayed.notify).not.toEqual(rich.nodes[1]?.ui);
    expect(docToBody(doc)).toEqual(rich);
    expect(displayPositions(doc, new Map(), 900)).toBeDefined();
    expect(docToBody(doc)).toEqual(rich);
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

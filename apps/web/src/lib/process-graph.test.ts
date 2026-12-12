import { describe, expect, it } from 'vitest';
import { isCurrentProcessGraph } from './process-graph';
import { bodyToDoc, docToBody } from '@/components/urm/canvas/model/body-layout';

describe('current process graph validation', () => {
  const current = {
    schema_version: 1,
    start: 'choose',
    launch_form: {
      kind: 'inline',
      schema: { type: 'object', properties: { role: { type: 'string' } } },
    },
    nodes: [
      { id: 'choose', type: 'condition', name: 'Роль' },
      {
        id: 'assign',
        type: 'action',
        action: 'directory.add_to_groups',
        inputs: { group_dns: ['cn=staff'] },
      },
    ],
    edges: [
      { from: 'choose', to: null, when: 'form.role == "manager"' },
      { from: 'choose', to: 'assign' },
    ],
  };

  it('accepts a valid v1 body without changing guards, order, or data', () => {
    const before = structuredClone(current);
    expect(isCurrentProcessGraph(current)).toBe(true);
    expect(current).toEqual(before);
  });

  it('preserves reusable-process exports through canvas serialization', () => {
    const body = {
      ...current,
      schema_version: 1 as const,
      launch_form: { ...current.launch_form, kind: 'inline' as const },
      nodes: [{ id: 'choose', type: 'set' as const, values: {} }],
      edges: [],
      outputs: { account_id: '{{ form.role }}' },
      outputs_schema: {
        type: 'object',
        properties: { account_id: { type: 'string' } },
        required: ['account_id'],
        additionalProperties: false,
      },
    };
    expect(isCurrentProcessGraph(body)).toBe(true);
    const saved = docToBody(bodyToDoc(body));
    expect(saved.outputs).toEqual(body.outputs);
    expect(saved.outputs_schema).toEqual(body.outputs_schema);
  });

  it.each([{ outputs: [] }, { outputs: null }, { outputs_schema: [] }, { outputs_schema: 'x' }])(
    'rejects malformed export containers at the graph boundary',
    (exportFields) => {
      expect(isCurrentProcessGraph({ ...current, ...exportFields })).toBe(false);
    },
  );

  it.each([
    { ...current, nodes: [{ id: 'done', type: 'end' }], start: 'done', edges: [] },
    { ...current, nodes: [{ ...current.nodes[0], expr: 'ignored.value' }, current.nodes[1]] },
    { ...current, edges: [{ from: 'choose', to: 'assign', when: null }] },
    { ...current, nodes: [], edges: [] },
    { ...current, start: 'missing' },
    { ...current, edges: [{ from: 'choose' }] },
    { ...current, edges: [{ from: 'choose', to: 'missing' }] },
    { ...current, schema_version: 2 },
    { schema_version: 1, steps: [] },
    null,
  ])('rejects malformed bodies without repairing them', (body) => {
    const before = structuredClone(body);
    expect(isCurrentProcessGraph(body)).toBe(false);
    expect(body).toEqual(before);
  });

  it.each([null, false, 7, []])('rejects a supplied non-string guard %s', (when) => {
    const body = { ...current, edges: [{ from: 'choose', to: null, when }] };
    expect(isCurrentProcessGraph(body)).toBe(false);
  });

  it('accepts name-only catalog references and rejects historical selectors', () => {
    expect(
      isCurrentProcessGraph({ ...current, launch_form: { kind: 'catalog', name: 'request' } }),
    ).toBe(true);
    expect(
      isCurrentProcessGraph({
        ...current,
        launch_form: { kind: 'catalog', name: 'request', version: 1 },
      }),
    ).toBe(false);
  });

  it('copies a current leaf graph without adding a terminal block', () => {
    const leaf = { schema_version: 1, start: 'assign', nodes: [current.nodes[1]], edges: [] };
    expect(isCurrentProcessGraph(leaf)).toBe(true);
  });
  it.each([{}, { attempts: 1 }, { backoff: null }, { attempts: 2, backoff: '2s' }])(
    'opens and copies canonical retry settings %j',
    (retry) => {
      const body = { ...current, nodes: [current.nodes[0], { ...current.nodes[1], retry }] };
      expect(isCurrentProcessGraph(body)).toBe(true);
    },
  );
  it.each([
    { attempts: 0 },
    { attempts: 1.5 },
    { attempts: '1' },
    { backoff: false },
    { unknown: 1 },
  ])('refuses malformed retry settings %j', (retry) => {
    expect(
      isCurrentProcessGraph({
        ...current,
        nodes: [current.nodes[0], { ...current.nodes[1], retry }],
      }),
    ).toBe(false);
  });
});

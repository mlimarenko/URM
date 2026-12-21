import { describe, expect, it } from 'vitest';
import type { ProcessBody, Violation } from '@/api';
import { graphViolationLabel, indexViolations, parseViolationPath } from './diagnostics';

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action' },
    { id: 'b', type: 'set', values: {} },
    { id: 'c', type: 'action' },
  ],
  edges: [
    { from: 'a', to: 'b' },
    { from: 'b', to: 'c' },
  ],
};

function violation(partial: Partial<Violation>): Violation {
  return { node_id: null, code: 'code', path: '/', message: 'message', ...partial };
}

describe('graphViolationLabel', () => {
  it('localizes local validator and API codes without exposing raw messages', () => {
    expect(graphViolationLabel('graph.unreachable', 'ru')).toBe(
      'Блок не соединён со стартом. Добавьте входящую связь.',
    );
    expect(graphViolationLabel('graph.start_missing', 'en')).toBe(
      'Choose an existing block as the start.',
    );
    expect(graphViolationLabel('node.missing_action', 'ru')).toBe(
      'Действие недоступно. Выберите действие из каталога.',
    );
    expect(graphViolationLabel('expression_syntax', 'ru')).toBe(
      'Проверьте выражение: оно пустое или содержит ошибку.',
    );
  });
});

describe('parseViolationPath', () => {
  it('maps a node field pointer to index and lossless relative pointer', () => {
    expect(parseViolationPath('/nodes/2/inputs/name')).toEqual({
      kind: 'node',
      index: 2,
      field: 'inputs/name',
    });
  });

  it('maps an edge pointer to index and field', () => {
    expect(parseViolationPath('/edges/1/when')).toEqual({
      kind: 'edge',
      index: 1,
      field: 'when',
    });
  });

  it('maps a bare node pointer and collection pointers', () => {
    expect(parseViolationPath('/nodes/0')).toEqual({ kind: 'node', index: 0 });
    expect(parseViolationPath('/nodes')).toEqual({ kind: 'nodes' });
    expect(parseViolationPath('/edges')).toEqual({ kind: 'edges' });
  });

  it('treats a top-level pointer as graph level', () => {
    expect(parseViolationPath('/')).toEqual({ kind: 'graph' });
    expect(parseViolationPath('/start')).toEqual({ kind: 'graph' });
    expect(parseViolationPath('/schema_version')).toEqual({ kind: 'graph' });
  });

  it('unescapes JSON-Pointer tokens', () => {
    expect(parseViolationPath('/nodes/0/inputs/a~1b')).toEqual({
      kind: 'node',
      index: 0,
      field: 'inputs/a~1b',
    });
  });
});

describe('indexViolations', () => {
  it('keeps escaped keys and dotted keys distinct from nested inputs', () => {
    const index = indexViolations(
      [
        violation({ path: '/nodes/0/inputs/a.b' }),
        violation({ path: '/nodes/0/inputs/a/b' }),
        violation({ path: '/nodes/0/inputs/a~1b/~0name' }),
      ],
      body,
    );
    expect([...(index.byField.get('a')?.keys() ?? [])]).toEqual([
      'inputs/a.b',
      'inputs/a/b',
      'inputs/a~1b/~0name',
    ]);
  });
  const violations: Violation[] = [
    violation({ code: 'required_input', node_id: 'c', path: '/nodes/2/inputs/name' }),
    violation({ code: 'invalid_edge_when', path: '/edges/1/when' }),
    violation({ code: 'nonterminating_node', path: '/nodes' }),
    violation({ code: 'unknown_top_level_key', path: '/bogus' }),
    violation({ code: 'unreachable_node', node_id: 'a', path: '/nodes' }),
    violation({ code: 'input_type', node_id: 'a', path: '/nodes/0/inputs/a~1b' }),
  ];

  it('indexes node violations by resolved node id and field', () => {
    const index = indexViolations(violations, body);

    expect(index.byNode.get('c')?.map((entry) => entry.code)).toEqual(['required_input']);
    expect(
      index.byField
        .get('c')
        ?.get('inputs/name')
        ?.map((entry) => entry.code),
    ).toEqual(['required_input']);
    expect(
      index.byField
        .get('a')
        ?.get('inputs/a~1b')
        ?.map((entry) => entry.code),
    ).toEqual(['input_type']);
  });

  it('indexes edge violations by edge position', () => {
    const index = indexViolations(violations, body);

    expect(index.byEdgeIndex.get(1)?.map((entry) => entry.code)).toEqual(['invalid_edge_when']);
  });

  it('binds node-level violations that carry node_id while the pointer is graph-level', () => {
    const index = indexViolations(violations, body);

    expect(index.byNode.get('a')?.map((entry) => entry.code)).toEqual([
      'unreachable_node',
      'input_type',
    ]);
    expect(index.graph.some((entry) => entry.code === 'unreachable_node')).toBe(false);
  });

  it('collects graph-level violations separately', () => {
    const index = indexViolations(violations, body);

    expect(index.graph.map((entry) => entry.code)).toEqual([
      'nonterminating_node',
      'unknown_top_level_key',
    ]);
  });
});

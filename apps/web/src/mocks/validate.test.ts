import { describe, expect, it } from 'vitest';
import { validateBody } from './validate';

describe('mock graph boundary', () => {
  it('reports malformed nodes and edges rather than throwing before 422', () => {
    const violations = validateBody({
      schema_version: 1,
      start: 'done',
      nodes: [null],
      edges: [null],
    });
    expect(violations.map((item) => item.code)).toEqual(['node_not_object', 'edge_not_object']);
  });
  it('rejects a number where the node identifier must be a string', () => {
    const violations = validateBody({
      schema_version: 1,
      start: 'done',
      nodes: [{ id: 12, type: 'set', values: {} }],
      edges: [],
    });
    expect(violations.some((item) => item.code === 'node_missing_id')).toBe(true);
  });
  it.each([
    [5, 'ui должен быть объектом'],
    [{ x: 1 }, 'ui: поле «y» должно быть числом'],
    [{ x: 'left', y: 2 }, 'ui: поле «x» должно быть числом'],
    [{ x: 1, y: 2, z: 3 }, 'ui: неизвестное поле «z»'],
  ])('rejects malformed ui %j as invalid_ui', (ui, message) => {
    const violations = validateBody({
      schema_version: 1,
      start: 'done',
      nodes: [{ id: 'done', type: 'condition', ui }],
      edges: [],
    });
    expect(violations).toContainEqual({
      node_id: 'done',
      code: 'invalid_ui',
      path: '/nodes/0/ui',
      message,
    });
  });
  it('accepts finite decimal and negative coordinates, and a node without ui', () => {
    const placed = validateBody({
      schema_version: 1,
      start: 'done',
      nodes: [{ id: 'done', type: 'condition', ui: { x: 12.5, y: -3 } }],
      edges: [],
    });
    const unplaced = validateBody({
      schema_version: 1,
      start: 'done',
      nodes: [{ id: 'done', type: 'condition' }],
      edges: [],
    });
    expect(placed.some((item) => item.code === 'invalid_ui')).toBe(false);
    expect(unplaced.some((item) => item.code === 'invalid_ui')).toBe(false);
  });
  it('matches known sets by membership: types, keys, on_fail and edge fields', () => {
    const codes = validateBody({
      schema_version: 1,
      start: 'a',
      extra: true,
      nodes: [
        { id: 'a', type: 'not-a-type' },
        { id: 'b', type: 'action', action: 'missing.action', inputs: {}, on_fail: 'explode' },
        { id: 'c', type: 'condition', mystery: 1 },
      ],
      edges: [{ from: 'a', to: 'c', bogus: true }],
    }).map((item) => item.code);
    expect(codes).toContain('unknown_top_level_key');
    expect(codes).toContain('unknown_node_type');
    expect(codes).toContain('node_unknown_key');
    expect(codes).toContain('invalid_on_fail');
    expect(codes).toContain('edge_unknown_key');
  });
});

describe('canonical terminal-branch graph', () => {
  it('escapes and orders unknown edge keys before expression diagnostics', () => {
    const violations = validateBody({
      schema_version: 1,
      start: 'a',
      nodes: [{ id: 'a', type: 'condition' }],
      edges: [{ from: 'a', to: null, 'z/~': true, 'a/': true, when: '{{' }],
    });
    expect(violations.map(({ code, path }) => ({ code, path }))).toEqual([
      { code: 'edge_unknown_key', path: '/edges/0/a~1' },
      { code: 'edge_unknown_key', path: '/edges/0/z~1~0' },
      { code: 'expression_syntax', path: '/edges/0/when' },
      { code: 'missing_default_edge', path: '/nodes/0' },
    ]);
  });
  it('matches backend edge diagnostic order and excludes unresolved edges from graph rules', () => {
    const violations = validateBody({
      schema_version: 1,
      start: 'a',
      nodes: [
        { id: 'a', type: 'condition' },
        { id: 'b', type: 'condition' },
      ],
      edges: [
        { from: 'missing', when: 5 },
        { from: 'a', to: 12 },
        { from: 'a', to: 'missing' },
        { from: 'a', to: 'a', when: 'True' },
      ],
    });
    expect(violations.map(({ code, path }) => ({ code, path }))).toEqual([
      { code: 'invalid_edge_when', path: '/edges/0/when' },
      { code: 'unknown_edge_source', path: '/edges/0/from' },
      { code: 'edge_missing_target', path: '/edges/0/to' },
      { code: 'invalid_edge_to', path: '/edges/1/to' },
      { code: 'unknown_edge_target', path: '/edges/2/to' },
      { code: 'unreachable_node', path: '/nodes/1' },
      { code: 'closed_cycle', path: '/nodes/0' },
      { code: 'missing_default_edge', path: '/nodes/0' },
    ]);
  });
  it('rejects the removed end type and condition.expr field', () => {
    const endNode = validateBody({
      schema_version: 1,
      start: 'done',
      nodes: [{ id: 'done', type: 'end' }],
      edges: [],
    }).map((item) => item.code);
    const expr = validateBody({
      schema_version: 1,
      start: 'check',
      nodes: [{ id: 'check', type: 'condition', expr: 'form.ok' }],
      edges: [],
    }).map((item) => item.code);
    expect(endNode).toContain('unknown_node_type');
    expect(expr).toEqual(['node_unknown_key']);
  });

  it('accepts a null target as an explicit terminal branch', () => {
    const codes = validateBody({
      schema_version: 1,
      start: 'only',
      nodes: [{ id: 'only', type: 'set', values: {} }],
      edges: [{ from: 'only', to: null }],
    }).map((item) => item.code);
    expect(codes).not.toContain('unknown_edge_target');
    expect(codes).toEqual([]);
  });

  it('accepts a leaf node that finishes after processing, any kind', () => {
    for (const type of ['action', 'wait', 'set', 'condition', 'approval'] as const) {
      const node =
        type === 'action'
          ? { id: 'x', type, action: 'mail.set_enabled', inputs: {} }
          : type === 'wait'
            ? { id: 'x', type, until: '{{ run.now }}' }
            : type === 'set'
              ? { id: 'x', type, values: {} }
              : type === 'approval'
                ? { id: 'x', type, assignees: 'a@example.invalid', timeout: '30m' }
                : { id: 'x', type };
      const codes = validateBody({
        schema_version: 1,
        start: 'x',
        nodes: [node],
        edges: [],
      }).map((item) => item.code);
      expect(codes, type).not.toContain('closed_cycle');
      expect(codes, type).not.toContain('missing_default_edge');
    }
  });

  it('rejects a closed cycle with no structural exit', () => {
    const codes = validateBody({
      schema_version: 1,
      start: 'a',
      nodes: [
        { id: 'a', type: 'condition' },
        { id: 'b', type: 'condition' },
      ],
      edges: [
        { from: 'a', to: 'b' },
        { from: 'b', to: 'a' },
      ],
    }).map((item) => item.code);
    expect(codes).toEqual(['closed_cycle', 'closed_cycle']);
  });

  it('requires exactly one unconditional default when a node has outgoing edges', () => {
    const noDefault = validateBody({
      schema_version: 1,
      start: 'a',
      nodes: [{ id: 'a', type: 'condition' }],
      edges: [{ from: 'a', to: null, when: 'form.ok' }],
    }).map((item) => item.code);
    const twoDefaults = validateBody({
      schema_version: 1,
      start: 'a',
      nodes: [
        { id: 'a', type: 'set', values: {} },
        { id: 'b', type: 'set', values: {} },
      ],
      edges: [
        { from: 'a', to: 'b' },
        { from: 'a', to: null },
      ],
    }).map((item) => item.code);
    expect(noDefault).toEqual(['missing_default_edge']);
    expect(twoDefaults).toEqual(['multiple_default_edges']);
  });

  it('rejects a non-string, non-null when and a blank bare expression', () => {
    const codes = validateBody({
      schema_version: 1,
      start: 'a',
      nodes: [{ id: 'a', type: 'condition' }],
      edges: [
        { from: 'a', to: null, when: '   ' },
        { from: 'a', to: null, when: 5 },
      ],
    }).map((item) => item.code);
    expect(codes).toContain('expression_syntax');
    expect(codes).toContain('invalid_edge_when');
  });

  it('accepts a form node with an inline or catalog definition and validates it', () => {
    const inline = validateBody({
      schema_version: 1,
      start: 'ask',
      nodes: [
        {
          id: 'ask',
          type: 'form',
          form: { kind: 'inline', schema: { type: 'object', properties: {} } },
          timeout: 'PT72H',
        },
      ],
      edges: [],
    }).map((item) => item.code);
    const catalog = validateBody({
      schema_version: 1,
      start: 'ask',
      nodes: [{ id: 'ask', type: 'form', form: { kind: 'catalog', name: 'details' } }],
      edges: [],
    }).map((item) => item.code);
    const broken = validateBody({
      schema_version: 1,
      start: 'ask',
      nodes: [{ id: 'ask', type: 'form', form: { kind: 'catalog', name: '', version: 0 } }],
      edges: [],
    }).map((item) => item.code);
    expect(inline).not.toContain('form_definition');
    expect(catalog).not.toContain('form_definition');
    expect(broken).toContain('form_definition');
  });

  it('rejects a form node without a definition', () => {
    const codes = validateBody({
      schema_version: 1,
      start: 'ask',
      nodes: [{ id: 'ask', type: 'form' }],
      edges: [],
    }).map((item) => item.code);
    expect(codes).toContain('form_definition');
  });
});

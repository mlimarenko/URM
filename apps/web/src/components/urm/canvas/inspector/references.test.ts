import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import type { ActionDefinition, ProcessNode } from '@/api';
import { buildReferences, referenceText, typedReferences } from './references';

it('filters candidate references by the check destination without adding answer to ordinary contexts', () => {
  const numeric = { kinds: ['integer'], items: [], secret: false };
  const text = { kinds: ['string'], items: [], secret: false };
  const candidates = [
    {
      namespace: 'answer' as const,
      options: ['answer.count', 'answer.email', 'answer.secret'],
      types: new Map([
        ['answer.count', numeric],
        ['answer.email', text],
        ['answer.secret', { ...text, secret: true }],
      ]),
    },
  ];
  expect(
    typedReferences(candidates, { type: 'integer' }, {}).flatMap((group) => group.options),
  ).toEqual(['answer.count']);
  const ordinary = buildReferences({
    nodes: [{ id: 'read', type: 'set', values: {} }],
    edges: [],
    start: 'read',
    context: { phase: 'NODE_ENTRY', nodeId: 'read' },
    catalog: [],
    formFields: [],
  });
  expect(ordinary.some((group) => group.namespace === 'answer')).toBe(false);
});

function definition(name: string, outputs: unknown): ActionDefinition {
  return {
    name,
    package: 'directory',
    ...mockPluginIdentity,
    form_check: false,
    provider_kinds: ['add_to_groups'],
    inputs_schema: {},
    outputs_schema: outputs,
    undo: null,
  };
}

const outputs = {
  type: 'object',
  properties: { id: { type: 'string' }, dn: { type: 'string' } },
  required: ['id', 'dn'],
};

const nodes: ProcessNode[] = [
  { id: 'first', type: 'action', action: 'directory.add' },
  { id: 'second', type: 'action', action: 'directory.add' },
  { id: 'writer', type: 'set', values: { token: '', other: '' } },
  { id: 'finish', type: 'set', values: {} },
];

const graph = {
  nodes,
  start: 'first',
  edges: [
    { from: 'first', to: 'second' },
    { from: 'second', to: 'writer' },
    { from: 'writer', to: 'finish' },
  ],
};

function optionsFor(groups: ReturnType<typeof buildReferences>, namespace: string): string[] {
  return groups.find((group) => group.namespace === namespace)?.options ?? [];
}

describe('buildReferences', () => {
  it('offers typed child outputs only where the child dominates the read', () => {
    const input = {
      nodes: [
        { id: 'child', type: 'subflow', template: 'x' },
        { id: 'read', type: 'set', values: {} },
      ] as ProcessNode[],
      start: 'child',
      edges: [{ from: 'child', to: 'read' }],
      catalog: [],
      formFields: [],
      childOutputSchemas: new Map([['child', outputs]]),
      destination: { schema: { type: 'string' }, root: { type: 'string' } },
    };
    expect(
      optionsFor(
        buildReferences({ ...input, context: { phase: 'NODE_ENTRY', nodeId: 'read' } }),
        'steps',
      ),
    ).toEqual(['steps.child.output.id', 'steps.child.output.dn']);
    expect(
      optionsFor(
        buildReferences({ ...input, context: { phase: 'NODE_ENTRY', nodeId: 'child' } }),
        'steps',
      ),
    ).toEqual([]);
    expect(
      optionsFor(
        buildReferences({
          ...input,
          context: { phase: 'NODE_ENTRY', nodeId: 'read' },
          destination: { schema: { type: 'integer' }, root: { type: 'integer' } },
        }),
        'steps',
      ),
    ).toEqual([]);
  });

  it('intersects producers across reachable explicit and implicit graph exits', () => {
    const input = {
      nodes: [
        { id: 'common', type: 'subflow', template: 'x' },
        { id: 'branch', type: 'condition' },
        { id: 'partial', type: 'subflow', template: 'x' },
        { id: 'exit', type: 'set' },
        { id: 'unreachable', type: 'set' },
      ] as ProcessNode[],
      start: 'common',
      edges: [
        { from: 'common', to: 'branch' },
        { from: 'branch', to: null },
        { from: 'branch', to: 'partial' },
        { from: 'partial', to: 'exit' },
      ],
      context: { phase: 'GRAPH_OUTPUT' as const },
      catalog: [],
      formFields: [],
      childOutputSchemas: new Map([
        ['common', outputs],
        ['partial', outputs],
      ]),
    };
    expect(optionsFor(buildReferences(input), 'steps')).toEqual([
      'steps.common.output.id',
      'steps.common.output.dn',
    ]);
    expect(
      optionsFor(
        buildReferences({
          ...input,
          edges: [
            { from: 'common', to: 'branch' },
            { from: 'branch', to: 'common' },
          ],
        }),
        'steps',
      ),
    ).toEqual([]);
  });
  it('does not guarantee conditional late-form outputs, but preserves declared optional launch reads', () => {
    const conditional = {
      type: 'object',
      required: ['always', 'conditional'],
      properties: {
        always: { type: 'string' },
        conditional: {
          type: 'string',
          default: 'value',
          'x-urm-visible-if': { field: 'always', operator: '==', literal: 'yes' },
        },
      },
    };
    const groups = buildReferences({
      catalog: [],
      nodes: [
        { id: 'collect', type: 'form', form: { kind: 'inline', schema: conditional } },
        { id: 'consume', type: 'set', values: {} },
      ],
      start: 'collect',
      edges: [{ from: 'collect', to: 'consume' }],
      context: { phase: 'NODE_ENTRY', nodeId: 'consume' },
      formFields: [{ name: 'optional', secret: false, schema: conditional.properties.conditional }],
    });
    expect(optionsFor(groups, 'steps')).toEqual(['steps.collect.output.always']);
    expect(optionsFor(groups, 'form')).toEqual(['form.optional']);
  });
  it('rejects a producer bypassed by a diamond even when it is declared earlier', () => {
    const input = {
      nodes: [
        { id: 'branch', type: 'condition' },
        { id: 'producer', type: 'action', action: 'directory.add' },
        { id: 'consumer', type: 'set', values: {} },
      ] as ProcessNode[],
      start: 'branch',
      edges: [
        { from: 'branch', to: 'producer', when: 'true' },
        { from: 'branch', to: 'consumer' },
        { from: 'producer', to: 'consumer' },
      ],
      context: { phase: 'NODE_ENTRY' as const, nodeId: 'consumer' },
      catalog: [definition('directory.add', outputs)],
      formFields: [],
    };
    expect(optionsFor(buildReferences(input), 'steps')).toEqual([]);
  });
  it('offers outputs of dominating action nodes only', () => {
    const groups = buildReferences({
      ...graph,
      context: { phase: 'NODE_ENTRY', nodeId: 'writer' },
      catalog: [definition('directory.add', outputs)],
      formFields: [{ name: 'source', secret: false, schema: { type: 'string' } }],
    });
    expect(optionsFor(groups, 'steps')).toEqual([
      'steps.first.output.id',
      'steps.first.output.dn',
      'steps.second.output.id',
      'steps.second.output.dn',
    ]);
    expect(optionsFor(groups, 'form')).toEqual(['form.source']);
    expect(optionsFor(groups, 'run')).toEqual(['run.id', 'run.now']);
  });

  it('excludes the node itself and non-dominating nodes', () => {
    const groups = buildReferences({
      ...graph,
      context: { phase: 'NODE_ENTRY', nodeId: 'second' },
      catalog: [definition('directory.add', outputs)],
      formFields: [],
    });
    const steps = optionsFor(groups, 'steps');
    expect(steps).toContain('steps.first.output.id');
    expect(steps.some((option) => option.includes('steps.second'))).toBe(false);
    expect(steps.some((option) => option.includes('steps.writer'))).toBe(false);
    expect(steps.some((option) => option.includes('steps.finish'))).toBe(false);
  });

  it('offers vars only from dominating set nodes', () => {
    const early = buildReferences({
      ...graph,
      context: { phase: 'NODE_ENTRY', nodeId: 'writer' },
      catalog: undefined,
      formFields: [],
    });
    expect(optionsFor(early, 'vars')).toEqual([]);
    const late = buildReferences({
      ...graph,
      context: { phase: 'NODE_ENTRY', nodeId: 'finish' },
      catalog: undefined,
      formFields: [],
    });
    expect(optionsFor(late, 'vars')).toEqual(['vars.token', 'vars.other']);
  });

  it('omits namespaces with nothing to offer but always offers run', () => {
    const groups = buildReferences({
      nodes: [{ id: 'only', type: 'set', values: {} }],
      start: 'only',
      edges: [],
      context: { phase: 'NODE_ENTRY', nodeId: 'only' },
      catalog: undefined,
      formFields: [],
    });
    expect(groups.map((group) => group.namespace)).toEqual(['run']);
  });
});

describe('referenceText', () => {
  it('wraps a template reference and leaves a bare expression alone', () => {
    expect(referenceText('form.source', 'template')).toBe('{{ form.source }}');
    expect(referenceText('steps.a.output.id', 'bare')).toBe('steps.a.output.id');
  });
});

describe('canonical structural fixture parity', () => {
  const fixtures = JSON.parse(
    readFileSync('../worker/tests/fixtures/path_availability.json', 'utf8'),
  ) as {
    cases: {
      name: string;
      accept: boolean;
      body: {
        start: string;
        nodes: ProcessNode[];
        edges: { from: string; to: string | null; when?: string }[];
      };
    }[];
  };
  const contexts = new Map<string, readonly ['NODE_ENTRY' | 'EDGE_AFTER_SOURCE', string]>([
    ['reordered valid', ['NODE_ENTRY', 'consumer']],
    ['unsafe diamond despite literal true', ['NODE_ENTRY', 'consumer']],
    ['after source guard', ['EDGE_AFTER_SOURCE', 'producer']],
    ['continue guard has no guaranteed output', ['EDGE_AFTER_SOURCE', 'producer']],
    ['pause guard has no guaranteed output', ['EDGE_AFTER_SOURCE', 'producer']],
    ['continue node has no guaranteed output', ['NODE_ENTRY', 'consumer']],
    ['rollback success output is guaranteed', ['NODE_ENTRY', 'consumer']],
    ['fresh start self read with backedge', ['NODE_ENTRY', 'producer']],
    ['valid producer domination through cycle', ['NODE_ENTRY', 'consumer']],
    ['dominating condition is not producer', ['NODE_ENTRY', 'consumer']],
    ['unknown producer', ['NODE_ENTRY', 'consumer']],
  ] as const);
  // Parser-only strings/metadata cases are checked by API/worker; the picker
  // consumes graph context and declared schemas, never parses raw templates.
  it.each(fixtures.cases.filter((fixture) => contexts.has(fixture.name)))('$name', (fixture) => {
    const context = contexts.get(fixture.name);
    if (!context) throw new Error('Missing fixture context');
    const groups = buildReferences({
      ...fixture.body,
      context: { phase: context[0], nodeId: context[1] },
      catalog: [
        definition('value', {
          type: 'object',
          properties: { value: { type: 'string' } },
          required: ['value'],
        }),
      ],
      formFields: [],
    });
    expect(optionsFor(groups, 'steps').includes('steps.producer.output.value')).toBe(
      fixture.accept,
    );
  });
});

describe('canonical direct output fixture parity', () => {
  const fixtures = JSON.parse(
    readFileSync('../worker/tests/fixtures/output_bindings.json', 'utf8'),
  ) as {
    cases: {
      name: string;
      source: Record<string, unknown>;
      destination: Record<string, unknown>;
      accept: boolean;
      required?: boolean;
      defs?: Record<string, unknown>;
      reference_depth?: number;
      text?: string;
    }[];
  };
  // The picker inserts only direct native paths; mixed/computed expression
  // acceptance belongs to the canonical parser and is not inferred here.
  it.each(fixtures.cases.filter((fixture) => fixture.text === undefined))('$name', (fixture) => {
    const defs: Record<string, unknown> = { ...fixture.defs };
    if (fixture.reference_depth) {
      for (let index = 0; index < fixture.reference_depth; index++) {
        defs[`Level${String(index)}`] =
          index + 1 === fixture.reference_depth
            ? { type: 'string' }
            : { $ref: `#/$defs/Level${String(index + 1)}` };
      }
    }
    const source = {
      type: 'object',
      properties: { value: fixture.source },
      required: fixture.required === false ? [] : ['value'],
      $defs: defs,
    };
    const groups = buildReferences({
      start: 'producer',
      nodes: [
        { id: 'consumer', type: 'action', action: 'consumer' },
        { id: 'producer', type: 'action', action: 'producer' },
      ],
      edges: [{ from: 'producer', to: 'consumer' }],
      context: { phase: 'NODE_ENTRY', nodeId: 'consumer' },
      catalog: [definition('producer', source)],
      formFields: [],
      destination: { schema: fixture.destination, root: fixture.destination },
    });
    expect(optionsFor(groups, 'steps').includes('steps.producer.output.value')).toBe(
      fixture.accept,
    );
  });
});

describe('declared typed paths and late forms', () => {
  it('omits unrepresentable form/vars names with a diagnostic and keeps secret launch fields direct and classified', () => {
    const names = ['a-b', 'имя', '__class__'];
    const input = {
      nodes: [
        {
          id: 'writer',
          type: 'set' as const,
          values: Object.fromEntries(names.map((name) => [name, 'value'])),
        },
        { id: 'target', type: 'set' as const },
      ],
      start: 'writer',
      edges: [{ from: 'writer', to: 'target' }],
      context: { phase: 'NODE_ENTRY' as const, nodeId: 'target' },
      catalog: [],
      formFields: [
        ...names.map((name) => ({ name, secret: false, schema: { type: 'string' } })),
        { name: 'get', secret: true, schema: { type: 'string', writeOnly: true } },
      ],
    };
    const groups = buildReferences(input);
    expect(optionsFor(groups, 'form')).toEqual([]);
    expect(optionsFor(groups, 'vars')).toEqual([]);
    expect(groups.find((group) => group.namespace === 'form')?.unavailableNames).toEqual(names);
    expect(groups.find((group) => group.namespace === 'vars')?.unavailableNames).toEqual(names);
    const schema = { type: 'string', writeOnly: true };
    expect(
      optionsFor(buildReferences({ ...input, destination: { schema, root: schema } }), 'form'),
    ).toEqual(['form.get']);
  });
  it('uses canonical dotted form and vars identifiers including dictionary-method names', () => {
    const names = ['get', 'items', '_name', 'ordinary'];
    const groups = buildReferences({
      nodes: [
        {
          id: 'writer',
          type: 'set',
          values: Object.fromEntries(names.map((name) => [name, 'value'])),
        },
        { id: 'target', type: 'set' },
      ],
      start: 'writer',
      edges: [{ from: 'writer', to: 'target' }],
      context: { phase: 'NODE_ENTRY', nodeId: 'target' },
      catalog: [],
      formFields: names.map((name) => ({
        name,
        secret: false,
        present: true,
        schema: { type: 'string' },
      })),
    });
    expect(optionsFor(groups, 'form')).toEqual(names.map((name) => `form.${name}`));
    expect(optionsFor(groups, 'vars')).toEqual(names.map((name) => `vars.${name}`));
  });
  it('offers an optional declared launch field (no required/default) for a bare condition read', () => {
    const groups = buildReferences({
      nodes: [
        { id: 'gate', type: 'condition' },
        { id: 'target', type: 'set' },
      ],
      start: 'gate',
      edges: [
        { from: 'gate', to: 'target', when: '' },
        { from: 'gate', to: null },
      ],
      context: { phase: 'EDGE_AFTER_SOURCE', nodeId: 'gate' },
      catalog: [],
      formFields: [{ name: 'enabled', secret: false, present: false, schema: { type: 'boolean' } }],
    });
    expect(optionsFor(groups, 'form')).toEqual(['form.enabled']);
    expect(
      groups.find((group) => group.namespace === 'form')?.fields?.map((field) => field.name),
    ).toEqual(['enabled']);
  });
  it('quotes actual Unicode, quote and backslash keys without inventing escape syntax', () => {
    const keys = ['имя', 'quoted"key', 'slash\\key', '__class__'];
    const schema = {
      type: 'object',
      properties: Object.fromEntries(keys.map((key) => [key, { type: 'string' }])),
      required: keys,
    };
    const groups = buildReferences({
      nodes: [
        { id: 'a-b', type: 'action', action: 'producer' },
        { id: 'target', type: 'set' },
      ],
      start: 'a-b',
      edges: [{ from: 'a-b', to: 'target' }],
      context: { phase: 'NODE_ENTRY', nodeId: 'target' },
      catalog: [definition('producer', schema)],
      formFields: [],
    });
    expect(optionsFor(groups, 'steps')).toEqual([
      'steps["a-b"].output["имя"]',
      'steps["a-b"].output["quoted\\"key"]',
      'steps["a-b"].output["slash\\\\key"]',
    ]);
  });
  const fields = {
    type: 'object',
    properties: {
      required: { type: 'string' },
      defaulted: { type: 'boolean', default: false },
      optional: { type: 'string' },
      items: { type: 'integer' },
      _name: { type: 'string' },
      'a-b': { type: 'string' },
      secret: { type: 'string', writeOnly: true },
      dropped_ref: { type: 'string' },
      nested: { type: 'object', properties: { value: { type: 'number' } }, required: ['value'] },
      nullableObject: {
        anyOf: [
          { type: 'object', properties: { value: { type: 'string' } }, required: ['value'] },
          { type: 'null' },
        ],
      },
    },
    required: [
      'required',
      'items',
      '_name',
      'a-b',
      'secret',
      'dropped_ref',
      'nested',
      'nullableObject',
    ],
  };
  const graph = {
    start: 'producer',
    nodes: [
      { id: 'producer', type: 'form' as const, form: { kind: 'inline' as const, schema: fields } },
      { id: 'consumer', type: 'set' as const },
    ],
    edges: [{ from: 'producer', to: 'consumer' }],
    context: { phase: 'NODE_ENTRY' as const, nodeId: 'consumer' },
    formFields: [],
    catalog: [],
  };
  it('offers flat required/default-applied late-form answers, quoting literal keys', () => {
    expect(optionsFor(buildReferences(graph), 'steps')).toEqual([
      'steps.producer.output.required',
      'steps.producer.output.defaulted',
      'steps.producer.output["items"]',
      'steps.producer.output["_name"]',
      'steps.producer.output["a-b"]',
      'steps.producer.output.dropped_ref',
    ]);
  });
  it('offers only required action leaves, not optional/defaulted/dropped/nullable containers', () => {
    expect(
      optionsFor(
        buildReferences({
          ...graph,
          nodes: [
            { id: 'producer', type: 'action', action: 'producer' },
            { id: 'consumer', type: 'set' },
          ],
          catalog: [definition('producer', fields)],
        }),
        'steps',
      ),
    ).toEqual([
      'steps.producer.output.required',
      'steps.producer.output["items"]',
      'steps.producer.output["_name"]',
      'steps.producer.output["a-b"]',
      'steps.producer.output.nested.value',
    ]);
  });
  it('offers secrets only to a direct classified secret action destination', () => {
    const schema = { type: 'string', writeOnly: true };
    expect(
      optionsFor(buildReferences({ ...graph, destination: { schema, root: schema } }), 'steps'),
    ).toEqual(['steps.producer.output.secret']);
  });
  it('never invents a catalog schema and recomputes when its exact pin changes', () => {
    const catalogGraph = {
      ...graph,
      nodes: [
        {
          id: 'producer',
          type: 'form' as const,
          form: { kind: 'catalog' as const, name: 'request', version: 2 },
        },
        { id: 'consumer', type: 'set' as const },
      ],
    };
    expect(optionsFor(buildReferences(catalogGraph), 'steps')).toEqual([]);
    expect(
      optionsFor(
        buildReferences({ ...catalogGraph, lateFormSchemas: new Map([['producer', fields]]) }),
        'steps',
      ),
    ).toContain('steps.producer.output.defaulted');
  });
});
import { mockPluginIdentity } from '@/mocks/db';

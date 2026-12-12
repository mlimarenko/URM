import type { ActionDefinition, ProcessBody, ProcessEdge, ProcessNode } from '@/api';
import {
  bindingObjectSchema,
  schemaBindingType,
  schemaObject,
  type BindingType,
} from '@/components/forms/schema-model';
import type { RunFormField } from './types';

/**
 * Conservative insertable references for an explicit read phase. Raw Jinja
 * remains editable; only the API/worker parser judges arbitrary expressions.
 *
 * - `form.<name>` — only when the process has a run form;
 * - `steps.<id>.output.<field>` — producers guaranteed on every structural
 *   path to the read, independent of declaration order and guard truth;
 * - `vars.<name>` — keys written by dominating `set` nodes;
 * - `run.id`, `run.now`.
 *
 * Typed destinations require a schema proof; vars stay untyped suggestions.
 */
export type ReferenceNamespace = 'form' | 'steps' | 'vars' | 'run' | 'answer';

export interface ReferenceGroup {
  namespace: ReferenceNamespace;
  /** References without delimiters, e.g. `steps.revoke.output.dn`. */
  options: string[];
  fields?: readonly RunFormField[];
  types?: ReadonlyMap<string, BindingType>;
  unavailableNames?: readonly string[];
}

type ReferenceContext =
  | { phase: 'NODE_ENTRY'; nodeId: string }
  | { phase: 'EDGE_AFTER_SOURCE'; nodeId: string }
  | { phase: 'GRAPH_OUTPUT' };

export interface ReferenceInput {
  nodes: readonly ProcessNode[];
  edges: readonly ProcessEdge[];
  start: string;
  context: ReferenceContext;
  catalog: readonly ActionDefinition[] | undefined;
  formFields: readonly RunFormField[];
  lateFormSchemas?: ReadonlyMap<string, unknown> | undefined;
  childOutputSchemas?: ReadonlyMap<string, unknown> | undefined;
  destination?: { schema: unknown; root: unknown; path?: readonly string[] };
}

function reachableIds(
  nodes: readonly ProcessNode[],
  edges: readonly ProcessEdge[],
  start: string,
): Set<string> {
  const ids = new Set(nodes.map((node) => node.id));
  const reachable = new Set<string>();
  const pending = [start];
  while (pending.length > 0) {
    const id = pending.pop();
    if (id === undefined || !ids.has(id) || reachable.has(id)) continue;
    reachable.add(id);
    pending.push(
      ...edges
        .filter((edge) => edge.from === id)
        .flatMap((edge) => (edge.to === null ? [] : [edge.to])),
    );
  }
  return reachable;
}

function commonDominators(
  id: string,
  edges: readonly ProcessEdge[],
  dominators: ReadonlyMap<string, Set<string>>,
): Set<string> {
  const parents = edges
    .filter((edge) => edge.to === id)
    .flatMap((edge) => {
      const parent = dominators.get(edge.from);
      return parent ? [parent] : [];
    });
  const common = [...(parents[0] ?? [])].filter((candidate) =>
    parents.every((parent) => parent.has(candidate)),
  );
  return new Set(common).add(id);
}

/** Same fixed-point structural intersection as graph.rs::structural_dominators. */
function availableNodes(
  nodes: readonly ProcessNode[],
  edges: readonly ProcessEdge[],
  start: string,
  context: ReferenceContext,
): Set<string> {
  const ids = reachableIds(nodes, edges, start);
  if (context.phase === 'GRAPH_OUTPUT') {
    const exits = [...ids].filter(
      (id) =>
        !edges.some((edge) => edge.from === id) ||
        edges.some((edge) => edge.from === id && edge.to === null),
    );
    if (exits.length === 0) return new Set();
    const sets = exits.map((nodeId) =>
      availableNodes(nodes, edges, start, { phase: 'EDGE_AFTER_SOURCE', nodeId }),
    );
    return new Set([...(sets[0] ?? [])].filter((id) => sets.every((set) => set.has(id))));
  }
  if (!ids.has(start) || !ids.has(context.nodeId)) return new Set();
  const dominators = new Map([...ids].map((id) => [id, new Set(id === start ? [id] : ids)]));
  let changed = true;
  while (changed) {
    changed = false;
    for (const id of ids) {
      if (id === start) continue;
      const common = commonDominators(id, edges, dominators);
      const previous = dominators.get(id);
      if (common.size !== previous?.size || [...common].some((key) => !previous.has(key))) {
        dominators.set(id, common);
        changed = true;
      }
    }
  }
  const result = new Set(dominators.get(context.nodeId));
  if (context.phase === 'NODE_ENTRY') result.delete(context.nodeId);
  return result;
}

function unique(values: readonly string[]): string[] {
  return [...new Set(values)].filter((value) => value.length > 0);
}

function secretFieldName(name: string): boolean {
  return [
    'password',
    'passwd',
    'secret',
    'token',
    'credential',
    'private_key',
    'api_key',
    'apikey',
  ].some((marker) => name.toLowerCase().includes(marker));
}

export function referencePath(namespace: ReferenceNamespace, keys: readonly string[]): string {
  if (namespace !== 'steps') return [namespace, ...keys].join('.');
  return (
    namespace +
    keys
      .map((key) =>
        /^[A-Za-z]\w*$/.test(key) && !['items', 'get'].includes(key)
          ? `.${key}`
          : `[${JSON.stringify(key)}]`,
      )
      .join('')
  );
}

function dottedFieldName(name: string): boolean {
  return /^[A-Za-z_]\w*$/.test(name) && !name.startsWith('__');
}

function presentOutput(
  name: string,
  property: unknown,
  required: readonly unknown[],
  form: boolean,
): boolean {
  if (name.startsWith('__')) return false;
  if (!form && name.endsWith('_ref')) return false;
  const field = schemaObject(property);
  // A conditional property may be hidden, so it is never a guaranteed naked
  // read — matching the API and worker presence proofs.
  if (field && Object.hasOwn(field, 'x-urm-visible-if')) return false;
  return required.includes(name) || (form && field !== null && Object.hasOwn(field, 'default'));
}

function outputProof(
  property: unknown,
  root: unknown,
  path: readonly string[],
  form: boolean,
): BindingType | null {
  const proof = schemaBindingType(property, root);
  if (!proof) return null;
  const secret = proof.secret || (!form && path.some(secretFieldName));
  if (secret && (proof.kinds.length !== 1 || proof.kinds[0] !== 'string')) return null;
  return { ...proof, secret };
}

function outputPaths(root: unknown, form = false): { keys: string[]; type: BindingType }[] {
  const result: { keys: string[]; type: BindingType }[] = [];
  function walk(raw: unknown, keys: string[], depth: number) {
    if (depth > 12) return;
    const object = bindingObjectSchema(raw, root);
    if (!object) return;
    const properties = schemaObject(object.properties) ?? {};
    const required = Array.isArray(object.required) ? object.required : [];
    for (const [name, property] of Object.entries(properties)) {
      if (!presentOutput(name, property, required, form)) continue;
      const path = [...keys, name];
      const proof = outputProof(property, root, path, form);
      if (proof) {
        result.push({ keys: path, type: proof });
      } else if (!form && !secretFieldName(name)) {
        walk(property, path, depth + 1);
      }
    }
  }
  walk(root, [], 0);
  return result;
}

function formReferences(fields: readonly RunFormField[]): ReferenceGroup {
  const formTypes = new Map<string, BindingType>();
  // Form/vars intake accepts dotted identifiers only, unlike literal steps keys.
  // Declaredness is the gate the API applies to a launch-form read; an optional
  // field is still offerable, so presence is deliberately not required here.
  const declared = fields.filter((field) => dottedFieldName(field.name));
  const form = unique(
    declared.flatMap((field) => {
      const text = referencePath('form', [field.name]);
      const type = schemaBindingType(
        field.bindingSchema ?? field.schema,
        field.schemaRoot ?? field.schema,
      );
      if (!type) return [];
      const secret = field.secret || type.secret;
      if (secret && (type.kinds.length !== 1 || type.kinds[0] !== 'string')) return [];
      formTypes.set(text, { ...type, secret });
      return [text];
    }),
  );
  return {
    namespace: 'form',
    options: form,
    fields: declared.filter((field) => formTypes.has(referencePath('form', [field.name]))),
    types: formTypes,
    unavailableNames: fields
      .filter((field) => !dottedFieldName(field.name))
      .map((field) => field.name),
  };
}

function producerSchema(node: ProcessNode, input: ReferenceInput): unknown {
  if (node.type === 'subflow') return input.childOutputSchemas?.get(node.id);
  if (node.type === 'form')
    return node.form?.kind === 'inline' ? node.form.schema : input.lateFormSchemas?.get(node.id);
  if (
    node.type !== 'action' ||
    !node.action ||
    node.on_fail === 'continue' ||
    node.on_fail === 'pause'
  )
    return undefined;
  return input.catalog?.find((item) => item.name === node.action)?.outputs_schema;
}

function stepReferences(producers: readonly ProcessNode[], input: ReferenceInput): ReferenceGroup {
  const stepTypes = new Map<string, BindingType>();
  const steps = producers
    .filter((node) => !node.id.startsWith('__'))
    .flatMap((node) => {
      return outputPaths(producerSchema(node, input), node.type === 'form').map(
        ({ keys, type }) => {
          const text = referencePath('steps', [node.id, 'output', ...keys]);
          stepTypes.set(text, type);
          return text;
        },
      );
    });
  return { namespace: 'steps', options: unique(steps), types: stepTypes };
}

function variableReferences(producers: readonly ProcessNode[]): ReferenceGroup {
  const names = producers.flatMap((node) =>
    node.type === 'set' ? Object.keys(node.values ?? {}) : [],
  );
  const vars = producers.flatMap((node) =>
    node.type === 'set'
      ? Object.keys(node.values ?? {})
          .filter(dottedFieldName)
          .map((key) => referencePath('vars', [key]))
      : [],
  );
  return {
    namespace: 'vars',
    options: unique(vars),
    unavailableNames: unique(names.filter((name) => !dottedFieldName(name))),
  };
}

function destinationType(input: ReferenceInput): BindingType | null {
  let destinationSchema = input.destination?.schema;
  if (input.destination?.path) {
    destinationSchema = input.destination.root;
    for (const key of input.destination.path) {
      const object = bindingObjectSchema(destinationSchema, input.destination.root);
      destinationSchema = schemaObject(object?.properties)?.[key];
    }
  }
  return input.destination ? schemaBindingType(destinationSchema, input.destination.root) : null;
}

function offeredType(
  actual: BindingType | undefined,
  expected: BindingType | null,
  typed: boolean,
): boolean {
  if (!typed) return !actual?.secret && (actual?.items.length ?? 0) === 0;
  if (!expected || !actual) return false;
  if (expected.secret !== actual.secret) return false;
  return (
    actual.items.join(',') === expected.items.join(',') &&
    actual.kinds.every(
      (kind) =>
        expected.kinds.includes(kind) || (kind === 'integer' && expected.kinds.includes('number')),
    )
  );
}

/**
 * The structural read scope of one node at an explicit read phase: the graph
 * half of `buildReferences` input, which every inspector derives the same way.
 */
export function nodeReadScope(
  body: ProcessBody,
  nodeId: string,
  phase: 'NODE_ENTRY' | 'EDGE_AFTER_SOURCE',
): Pick<ReferenceInput, 'nodes' | 'edges' | 'start' | 'context'> {
  return {
    nodes: body.nodes,
    edges: body.edges,
    start: body.start,
    context: { phase, nodeId },
  };
}

export function buildReferences(input: ReferenceInput): ReferenceGroup[] {
  const available = availableNodes(input.nodes, input.edges, input.start, input.context);
  const producers = input.nodes.filter((node) => available.has(node.id));
  const groups: ReferenceGroup[] = [
    formReferences(input.formFields),
    stepReferences(producers, input),
    variableReferences(producers),
    {
      namespace: 'run' as const,
      options: ['run.id', 'run.now'],
      types: new Map(
        ['run.id', 'run.now'].map((key) => [key, { kinds: ['string'], items: [], secret: false }]),
      ),
    },
  ];
  const expected = destinationType(input);
  return filterGroups(groups, expected, input.destination !== undefined);
}

export function typedReferences(
  groups: readonly ReferenceGroup[],
  schema: unknown,
  root: unknown,
): ReferenceGroup[] {
  return filterGroups(groups, schemaBindingType(schema, root), true);
}

function filterGroups(
  groups: readonly ReferenceGroup[],
  expected: BindingType | null,
  typed: boolean,
): ReferenceGroup[] {
  return groups.flatMap((group) => {
    const options = group.options.filter((option) =>
      offeredType(group.types?.get(option), expected, typed),
    );
    return options.length > 0 || (group.unavailableNames?.length ?? 0) > 0
      ? [
          {
            ...group,
            options,
            ...(group.fields
              ? {
                  fields: group.fields.filter((field) =>
                    options.includes(referencePath('form', [field.name])),
                  ),
                }
              : {}),
          },
        ]
      : [];
  });
}

/** Wrap a reference for a template value (`{{ ref }}`) or keep it bare. */
export function referenceText(reference: string, mode: 'template' | 'bare'): string {
  return mode === 'template' ? `{{ ${reference} }}` : reference;
}

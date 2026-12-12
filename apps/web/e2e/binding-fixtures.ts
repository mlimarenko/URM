import type { LaunchForm, ProcessBody } from '../src/api';

const BINDING_PRODUCER = 'e2e.bindings.produce';
const BINDING_CONSUMER = 'e2e.bindings.consume';

const fields = {
  count: { type: 'integer', title: 'Count' },
  enabled: { type: 'boolean', title: 'Enabled' },
  names: {
    type: 'array',
    title: 'Names',
    items: { type: 'string' },
    uniqueItems: true,
    maxItems: 100,
  },
  text: { type: 'string', title: 'Text' },
  credential: { type: 'string', title: 'Credential', writeOnly: true },
};

export const BINDING_FORM_SCHEMA = {
  type: 'object',
  title: 'Typed answer',
  properties: fields,
  required: ['count', 'enabled', 'names', 'text', 'credential'],
  additionalProperties: false,
};

/** Explicit source/destination manifests, never inferred from a test consumer. */
export const BINDING_ACTIONS = [
  {
    name: BINDING_PRODUCER,
    inputs: { type: 'object', properties: {}, additionalProperties: false },
    outputs: {
      ...BINDING_FORM_SCHEMA,
      properties: { ...fields, 'display-name': { type: 'string' } },
      required: [...BINDING_FORM_SCHEMA.required, 'display-name'],
    },
  },
  {
    name: BINDING_CONSUMER,
    inputs: {
      ...BINDING_FORM_SCHEMA,
      properties: { ...fields, count: { type: 'number', title: 'Count' } },
      required: ['count', 'enabled', 'names'],
    },
    outputs: { type: 'object', properties: {}, additionalProperties: false },
  },
];

export function bindingProcessBody(producer: 'action' | LaunchForm): ProcessBody {
  return {
    schema_version: 1,
    launch_form: {
      kind: 'inline',
      schema: {
        type: 'object',
        title: 'Binding launch',
        properties: {},
        required: [],
        additionalProperties: false,
      },
    },
    start: 'producer',
    // Declaration order deliberately differs from execution order.
    nodes: [
      {
        id: 'consumer',
        name: 'Потребитель',
        type: 'action',
        action: BINDING_CONSUMER,
        inputs: { count: 0, enabled: false, names: ['literal'], text: 'literal' },
      },
      producer === 'action'
        ? { id: 'producer', name: 'Источник', type: 'action', action: BINDING_PRODUCER }
        : { id: 'producer', name: 'Источник', type: 'form', form: producer },
    ],
    edges: [{ from: 'producer', to: 'consumer' }],
  };
}

export function diamondBindingBody(): ProcessBody {
  const body = bindingProcessBody('action');
  return {
    ...body,
    start: 'branch',
    nodes: [
      {
        ...body.nodes[0],
        id: 'consumer',
        type: 'action',
        inputs: { ...body.nodes[0]?.inputs, count: '{{ steps.producer.output.count }}' },
      },
      body.nodes[1]!,
      { id: 'branch', type: 'condition' },
    ],
    edges: [
      { from: 'branch', to: 'producer', when: 'true' },
      { from: 'branch', to: 'consumer' },
      { from: 'producer', to: 'consumer' },
    ],
  };
}

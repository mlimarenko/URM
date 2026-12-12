import type { ProcessBody } from '@/api';

/** Minimal single-node document: a leaf `set` finishes after processing. */
export function demoProcessBody(): ProcessBody {
  return {
    schema_version: 1,
    launch_form: {
      kind: 'inline',
      schema: {
        type: 'object',
        title: 'Launch',
        properties: {},
        required: [],
        additionalProperties: false,
      },
    },
    start: 'done',
    nodes: [{ id: 'done', type: 'set', values: {} }],
    edges: [],
  };
}

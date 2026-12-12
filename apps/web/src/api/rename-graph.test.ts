import { afterAll, afterEach, beforeAll, expect, it } from 'vitest';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { api, type ProcessBody } from './index';

const original: ProcessBody = {
  schema_version: 1,
  start: 'hyphen-id',
  nodes: [{ id: 'hyphen-id', type: 'set' }],
  edges: [{ from: 'hyphen-id', to: null }],
};
const renamed: ProcessBody = {
  schema_version: 1,
  start: 'producer',
  nodes: [{ id: 'producer', type: 'set' }],
  edges: [{ from: 'producer', to: null }],
};
const server = setupServer();
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

it('sends the unsaved graph to the canonical route and validates its returned graph', async () => {
  let submitted: unknown;
  server.use(
    http.post('/api/templates/graph/rename-node', async ({ request }) => {
      submitted = await request.json();
      return HttpResponse.json({ body: renamed });
    }),
  );
  expect(
    await api.renameGraphNode(original, 'hyphen-id', 'producer', new AbortController().signal),
  ).toEqual(renamed);
  expect(submitted).toEqual({ body: original, node_id: 'hyphen-id', next_id: 'producer' });
});

it('accepts a well-shaped incomplete draft without publication or topology validation', async () => {
  const incomplete: ProcessBody = {
    schema_version: 1,
    start: '',
    nodes: [{ id: 'producer', type: 'action' }],
    edges: [{ from: 'producer', to: 'not-yet-connected' }],
  };
  server.use(
    http.post('/api/templates/graph/rename-node', () => HttpResponse.json({ body: incomplete })),
  );
  expect(
    await api.renameGraphNode(original, 'hyphen-id', 'producer', new AbortController().signal),
  ).toEqual(incomplete);
});

it.each([
  {},
  original,
  {
    schema_version: 1,
    start: 'producer',
    nodes: [{ id: 'producer', type: 'set', values: [] }],
    edges: [],
  },
  {
    schema_version: 1,
    start: 'producer',
    nodes: [{ id: 'producer', type: 'approval', assignees: ['incorrect'] }],
    edges: [],
  },
])('rejects malformed rename bodies at the existing graph boundary (%j)', async (body) => {
  server.use(http.post('/api/templates/graph/rename-node', () => HttpResponse.json({ body })));
  await expect(
    api.renameGraphNode(original, 'hyphen-id', 'producer', new AbortController().signal),
  ).rejects.toThrow();
});

it.each([400, 401, 403, 422])(
  'keeps canonical HTTP failure %s as a rejected request',
  async (status) => {
    server.use(
      http.post('/api/templates/graph/rename-node', () =>
        HttpResponse.json(
          {
            violations: [
              {
                code: 'rename_expression',
                path: '/nodes/0/values/x',
                message: 'Value-free diagnostic',
              },
            ],
          },
          { status },
        ),
      ),
    );
    await expect(
      api.renameGraphNode(original, 'hyphen-id', 'producer', new AbortController().signal),
    ).rejects.toMatchObject({ status });
  },
);

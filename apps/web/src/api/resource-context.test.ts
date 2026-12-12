import { afterEach, expect, it, vi } from 'vitest';
import { dryRunTemplate, listTemplates, preflightTemplate, runTemplate } from './endpoints';

afterEach(() => {
  vi.unstubAllGlobals();
});

it('sends the exact observation and source UUID to each launch endpoint', async () => {
  const fetch = vi
    .fn<typeof globalThis.fetch>()
    .mockImplementation(() =>
      Promise.resolve(new Response('{}', { headers: { 'content-type': 'application/json' } })),
    );
  vi.stubGlobal('fetch', fetch);
  const context = {
    ref: {
      source_id: '00000000-0000-4000-8000-000000000001',
      resource_type: 'user',
      external_id: 'external-1',
    },
    observation_id: '00000000-0000-4000-8000-000000000002',
  };
  for (const call of [preflightTemplate, dryRunTemplate, runTemplate])
    await call('example', { source: context.ref.source_id }, 7, context);
  expect(fetch.mock.calls.map(([url]) => url)).toEqual([
    '/api/templates/example/preflight',
    '/api/templates/example/dry-run',
    '/api/templates/example/run',
  ]);
  for (const [, init] of fetch.mock.calls) {
    if (typeof init?.body !== 'string') throw new Error('Expected JSON body');
    expect(JSON.parse(init.body)).toEqual({
      variables: { source: context.ref.source_id },
      expected_revision: 7,
      resource_context: context,
    });
  }
});

it('passes the observation filter in the catalog request', async () => {
  const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(
    new Response(JSON.stringify({ items: [], total: 0 }), {
      headers: { 'content-type': 'application/json' },
    }),
  );
  vi.stubGlobal('fetch', fetch);
  await listTemplates({ published_only: true, resource_observation_id: 'read-id' });
  const url = fetch.mock.calls[0]?.[0];
  expect(url).toEqual(expect.stringContaining('resource_observation_id=read-id'));
});

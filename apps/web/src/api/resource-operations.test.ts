import { afterEach, expect, it, vi } from 'vitest';
import { executeResourceOperation, getResourceOperation, planResourceOperation } from './resources';
import type { ResourceDestination, ResourceOperationPlanInput } from './resource-types';

afterEach(() => {
  vi.unstubAllGlobals();
});
function operationFixture(destination: ResourceDestination | null = null) {
  const input: ResourceOperationPlanInput = {
    request: {
      target: {
        kind: 'object',
        ref: { source_id: 'uuid', resource_type: 'user', external_id: 'opaque' },
      },
      operation: 'edit',
      required_guarantee: 'backend_atomic',
      values: { name: 'new' },
      preconditions: { version: 'v1', expectations: {} },
      destination,
    },
    observation_id: 'get-id',
    idempotency_key: 'key',
  };
  const ticket = {
    id: 'operation-id',
    source_id: 'uuid',
    status: 'planned',
    request: input.request,
    plan: {
      guarantee: 'backend_atomic',
      allowed_attributes: ['name'],
      destination,
      preconditions: input.request.preconditions,
      serialization: 'urm_object',
      limitations: [],
      changes: [],
    },
    result: null,
    error: null,
    temporal_run_id: null,
  };
  return { input, ticket };
}

it('plans, reads and confirms one persisted operation identity', async () => {
  const { input, ticket } = operationFixture();
  const fetch = vi
    .fn<typeof globalThis.fetch>()
    .mockImplementation(() =>
      Promise.resolve(
        new Response(JSON.stringify(ticket), { headers: { 'content-type': 'application/json' } }),
      ),
    );
  vi.stubGlobal('fetch', fetch);
  await planResourceOperation('dir/name', input);
  await getResourceOperation('dir/name', 'operation-id');
  await executeResourceOperation('dir/name', 'operation-id');
  expect(fetch.mock.calls.map(([url]) => url)).toEqual([
    '/api/sources/dir%2Fname/resources/operations',
    '/api/sources/dir%2Fname/resources/operations/operation-id',
    '/api/sources/dir%2Fname/resources/operations/operation-id/execute',
  ]);
  const body = fetch.mock.calls[0]?.[1]?.body;
  if (typeof body !== 'string') throw new Error('missing JSON');
  expect(JSON.parse(body)).toEqual(input);
});

it('preserves the frozen initial account state supplied by the API', async () => {
  const { input, ticket } = operationFixture();
  const response = {
    ...ticket,
    plan: { ...ticket.plan, initial_account_state: { enabled: true } },
  };
  vi.stubGlobal(
    'fetch',
    vi.fn().mockResolvedValue(
      new Response(JSON.stringify(response), {
        headers: { 'content-type': 'application/json' },
      }),
    ),
  );
  await expect(planResourceOperation('directory', input)).resolves.toMatchObject({
    plan: { initial_account_state: { enabled: true } },
  });
});

it('rejects a malformed initial account state instead of silently dropping it', async () => {
  const { input, ticket } = operationFixture();
  const response = {
    ...ticket,
    plan: { ...ticket.plan, initial_account_state: { enabled: 'true' } },
  };
  vi.stubGlobal(
    'fetch',
    vi.fn().mockResolvedValue(
      new Response(JSON.stringify(response), {
        headers: { 'content-type': 'application/json' },
      }),
    ),
  );
  await expect(planResourceOperation('directory', input)).rejects.toMatchObject({
    code: 'invalid_provider_response',
  });
});

it('accepts the same frozen destination regardless of JSON key order', async () => {
  const destination: ResourceDestination = {
    name: 'new-parent',
    parent: { external_id: 'parent-1', resource_type: 'ou', source_id: 'uuid' },
  };
  const { input, ticket } = operationFixture(destination);
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValue(
        new Response(JSON.stringify(ticket), { headers: { 'content-type': 'application/json' } }),
      ),
  );
  await expect(planResourceOperation('directory', input)).resolves.toMatchObject({
    request: { destination },
    plan: { destination },
  });
});

it.each(['request', 'plan'] as const)(
  'rejects a substituted %s destination parent',
  async (part) => {
    const destination: ResourceDestination = {
      parent: { source_id: 'uuid', resource_type: 'ou', external_id: 'parent-1' },
      name: 'new-parent',
    };
    const { input, ticket } = operationFixture(destination);
    const response = structuredClone(ticket);
    response[part].destination = {
      ...destination,
      parent: { ...destination.parent, external_id: 'other-parent' },
    };
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(
        new Response(JSON.stringify(response), {
          headers: { 'content-type': 'application/json' },
        }),
      ),
    );
    await expect(planResourceOperation('directory', input)).rejects.toMatchObject({
      code: 'invalid_provider_response',
    });
  },
);

it('rejects a substituted operation ticket identity', async () => {
  vi.stubGlobal(
    'fetch',
    vi
      .fn()
      .mockResolvedValue(new Response('{}', { headers: { 'content-type': 'application/json' } })),
  );
  await expect(getResourceOperation('directory', 'expected')).rejects.toMatchObject({
    code: 'invalid_provider_response',
  });
});

it('accepts the provider metadata limitation and refuses an unknown marker', async () => {
  const { input, ticket } = operationFixture();
  const known = {
    ...ticket,
    plan: { ...ticket.plan, limitations: ['destination_parent_metadata'] },
  };
  vi.stubGlobal(
    'fetch',
    vi
      .fn<typeof globalThis.fetch>()
      .mockResolvedValue(
        new Response(JSON.stringify(known), { headers: { 'content-type': 'application/json' } }),
      ),
  );
  await expect(planResourceOperation('directory', input)).resolves.toMatchObject({
    plan: { limitations: ['destination_parent_metadata'] },
  });

  const unknown = {
    ...ticket,
    plan: { ...ticket.plan, limitations: ['future_unknown_marker'] },
  };
  vi.stubGlobal(
    'fetch',
    vi
      .fn<typeof globalThis.fetch>()
      .mockResolvedValue(
        new Response(JSON.stringify(unknown), { headers: { 'content-type': 'application/json' } }),
      ),
  );
  await expect(planResourceOperation('directory', input)).rejects.toMatchObject({
    code: 'invalid_provider_response',
  });
});

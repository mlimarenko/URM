import { afterEach, describe, expect, it, vi } from 'vitest';
import { api } from './index';
import { ApiError } from './http';
import {
  destinationGrant,
  grantSelector,
  targetGrant,
} from '@/components/urm/resource-grant-model';
import type { ResourceOperationGrant } from './resource-types';

const principal = '00000000-0000-4000-8000-000000000001';
const destinationChoice = { resource_type: 'group', operation: 'move', containers: ['ou'] };
const targetChoice = {
  resource_type: 'user',
  operation: 'update',
  target: 'object' as const,
  attributes: ['title'],
  reference: false,
};
const target: ResourceOperationGrant = targetGrant(
  principal,
  targetChoice,
  'object',
  ['user-1'],
  ['title'],
);
const destination: ResourceOperationGrant = destinationGrant(principal, destinationChoice, 'ou', [
  'ou-1',
]);

const response = (value: unknown, status = 200) =>
  new Response(value === undefined ? null : JSON.stringify(value), {
    status,
    headers: { 'content-type': 'application/json' },
  });

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('resource grant transport', () => {
  it('round-trips target and destination keys and deletes by the key without arrays', async () => {
    const fetch = vi
      .fn<typeof globalThis.fetch>()
      .mockResolvedValueOnce(response(undefined, 204))
      .mockResolvedValueOnce(response(undefined, 204))
      .mockResolvedValueOnce(response([target, destination]))
      .mockResolvedValueOnce(response(undefined, 204));
    vi.stubGlobal('fetch', fetch);

    await api.putResourceGrant('dir/name', target);
    await api.putResourceGrant('dir/name', destination);
    await expect(api.listResourceGrants('dir/name')).resolves.toEqual([target, destination]);
    await api.deleteResourceGrant('dir/name', grantSelector(destination));

    expect(fetch.mock.calls.map(([url]) => url)).toEqual([
      '/api/sources/dir%2Fname/resources/grants',
      '/api/sources/dir%2Fname/resources/grants',
      '/api/sources/dir%2Fname/resources/grants',
      '/api/sources/dir%2Fname/resources/grants',
    ]);
    expect(fetch.mock.calls.map(([, init]) => init?.method)).toEqual([
      'PUT',
      'PUT',
      'GET',
      'DELETE',
    ]);
    const bodies = [0, 1, 3].map((index) => {
      const body = fetch.mock.calls[index]?.[1]?.body;
      if (typeof body !== 'string') throw new Error('missing JSON body');
      return JSON.parse(body) as Record<string, unknown>;
    });
    expect(bodies[0]).toMatchObject({
      scope: 'target',
      container_type: '',
      external_ids: ['user-1'],
      attributes: ['title'],
    });
    expect(bodies[1]).toMatchObject({
      scope: 'destination',
      target: 'object',
      container_type: 'ou',
      external_ids: ['ou-1'],
      attributes: [],
    });
    expect(bodies[2]).toEqual({
      principal_id: principal,
      resource_type: 'group',
      operation: 'move',
      target: 'object',
      scope: 'destination',
      container_type: 'ou',
    });
    expect(bodies[2]).not.toHaveProperty('external_ids');
    expect(bodies[2]).not.toHaveProperty('attributes');
  });

  it('refuses malformed keys before sending and never repairs a response', async () => {
    const fetch = vi.fn<typeof globalThis.fetch>();
    vi.stubGlobal('fetch', fetch);

    const invalid: ResourceOperationGrant[] = [
      { ...target, target: 'collection', external_ids: ['user-1'] },
      { ...target, container_type: 'ou' },
      { ...target, scope: 'destination' },
      { ...destination, attributes: ['title'] },
      { ...destination, target: 'collection' },
      { ...destination, container_type: '' },
      { ...destination, container_type: 'Not-A-Name' },
      { ...destination, external_ids: [] },
      { ...target, principal_id: 'not-a-uuid' },
    ];
    for (const grant of invalid) {
      await expect(api.putResourceGrant('dir/name', grant)).rejects.toMatchObject({
        status: 400,
      });
    }
    expect(fetch).not.toHaveBeenCalled();

    vi.stubGlobal(
      'fetch',
      vi
        .fn<typeof globalThis.fetch>()
        .mockResolvedValue(response([{ ...destination, container_type: '' }])),
    );
    await expect(api.listResourceGrants('dir/name')).rejects.toMatchObject({
      status: 502,
      code: 'invalid_provider_response',
    });
  });

  it('keeps a forbidden or failed read as an error instead of an empty list', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn<typeof globalThis.fetch>()
        .mockImplementation(() => Promise.resolve(new Response('forbidden', { status: 403 }))),
    );
    const forbidden = await api.listResourceGrants('dir/name').catch((error: unknown) => error);
    expect(forbidden).toBeInstanceOf(ApiError);
    expect(forbidden).toMatchObject({ status: 403 });

    vi.stubGlobal(
      'fetch',
      vi
        .fn<typeof globalThis.fetch>()
        .mockImplementation(() => Promise.resolve(new Response('failed', { status: 500 }))),
    );
    await expect(api.listResourceGrants('dir/name')).rejects.toMatchObject({ status: 500 });
  });
});

describe('principal options transport', () => {
  it('uses the shared settings lookup and returns id/display_name only', async () => {
    const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(
      response({
        items: [{ id: principal, display_name: 'Администратор URM' }],
        total: 1,
      }),
    );
    vi.stubGlobal('fetch', fetch);
    await expect(api.listPrincipalOptions({ search: 'Админ', limit: 50 })).resolves.toEqual({
      items: [{ id: principal, display_name: 'Администратор URM' }],
      total: 1,
    });
    expect(fetch.mock.calls[0]?.[0]).toBe(
      '/api/settings/principals?search=%D0%90%D0%B4%D0%BC%D0%B8%D0%BD&limit=50',
    );
  });

  it('rejects forbidden and unknown principal shapes', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn<typeof globalThis.fetch>().mockResolvedValue(response(undefined, 403)),
    );
    await expect(api.listPrincipalOptions({})).rejects.toMatchObject({ status: 403 });

    vi.stubGlobal(
      'fetch',
      vi
        .fn<typeof globalThis.fetch>()
        .mockResolvedValue(
          response({ items: [{ id: 'not-a-uuid', display_name: 'x' }], total: 1 }),
        ),
    );
    await expect(api.listPrincipalOptions({})).rejects.toMatchObject({
      status: 502,
      code: 'invalid_provider_response',
    });
  });
});

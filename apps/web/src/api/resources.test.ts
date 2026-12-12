import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './http';
import { getResourceRead, readResource, submitResourceRead } from './resources';
import type { ResourceObject, ResourceReadTicket } from './resource-types';

const ref = { source_id: 'source-1', resource_type: 'user', external_id: 'immutable-1' };
const freshness = {
  origin: 'live' as const,
  observed_at: '2026-11-04T10:00:00Z',
  expires_at: null,
};
const object: ResourceObject = {
  ref,
  attributes: { name: 'Example' },
  version: null,
  freshness,
  redacted_fields: [],
  unavailable_fields: [],
  supported_operations: [],
};
const queued: ResourceReadTicket = {
  id: 'read-1',
  status: 'queued',
  expires_at: '2026-11-04T10:00:30Z',
  result: null,
  error: null,
};
const succeeded: ResourceReadTicket = { ...queued, status: 'succeeded', result: object };
const response = (value: unknown, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { 'content-type': 'application/json' },
  });

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('resource read transport', () => {
  it('polls one submitted ticket and forwards cancellation to HTTP', async () => {
    vi.useFakeTimers();
    const fetch = vi
      .fn<typeof globalThis.fetch>()
      .mockResolvedValueOnce(response(queued, 202))
      .mockResolvedValueOnce(response({ ...queued, status: 'running' }))
      .mockResolvedValueOnce(response(succeeded));
    vi.stubGlobal('fetch', fetch);
    const controller = new AbortController();
    const result = readResource('source/name', { kind: 'get', ref }, controller.signal);
    await vi.advanceTimersByTimeAsync(710);
    await expect(result).resolves.toEqual(succeeded);
    expect(fetch.mock.calls.map(([url]) => url)).toEqual([
      '/api/sources/source%2Fname/resources/read',
      '/api/sources/source%2Fname/resources/reads/read-1',
      '/api/sources/source%2Fname/resources/reads/read-1',
    ]);
    expect(fetch.mock.calls[0]?.[1]?.method).toBe('POST');
    expect(fetch.mock.calls[0]?.[1]?.signal).toBeInstanceOf(AbortSignal);
    expect(fetch.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1);
  });

  it('returns a known failed ticket without treating it as an empty result', async () => {
    const failed: ResourceReadTicket = {
      ...queued,
      status: 'failed',
      error: { code: 'unsupported' },
    };
    const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(response(failed, 202));
    vi.stubGlobal('fetch', fetch);
    await expect(readResource('source', { kind: 'get', ref })).resolves.toEqual(failed);
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it.each([422, 403, 503])(
    'preserves a fixed failure code at HTTP %s without raw details',
    async (status) => {
      vi.stubGlobal(
        'fetch',
        vi
          .fn()
          .mockResolvedValue(
            response({ code: 'unsupported', detail: 'private-provider-detail' }, status),
          ),
      );
      const error = await submitResourceRead('source', { kind: 'get', ref }).catch(
        (value: unknown) => value,
      );
      expect(error).toBeInstanceOf(ApiError);
      expect(error).toMatchObject({ status, code: 'unsupported' });
      expect(String(error)).not.toContain('private-provider-detail');
    },
  );

  it('rejects a substituted read identity', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(response({ ...succeeded, id: 'other-read' })));
    await expect(getResourceRead('source', 'read-1')).rejects.toMatchObject({
      code: 'identity_mismatch',
    });
  });

  it('rejects a successful result from another immutable object', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(
          response(
            { ...succeeded, result: { ...object, ref: { ...ref, external_id: 'other' } } },
            202,
          ),
        ),
    );
    await expect(readResource('source', { kind: 'get', ref })).rejects.toMatchObject({
      code: 'invalid_provider_response',
    });
  });

  it.each([
    { ...queued, status: 'succeeded', result: null },
    { ...queued, status: 'failed', error: { code: 'raw-secret-error' } },
    { ...succeeded, result: { ...object, attributes: [] } },
  ])('rejects malformed completion %j', async (value) => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(response(value, 202)));
    await expect(submitResourceRead('source', { kind: 'get', ref })).rejects.toMatchObject({
      code: 'invalid_provider_response',
    });
  });

  it('cancels pending polling without submitting another ticket', async () => {
    vi.useFakeTimers();
    const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(response(queued, 202));
    vi.stubGlobal('fetch', fetch);
    const controller = new AbortController();
    const result = readResource('source', { kind: 'get', ref }, controller.signal);
    const assertion = expect(result).rejects.toMatchObject({ name: 'AbortError' });
    await vi.advanceTimersByTimeAsync(1);
    controller.abort();
    await assertion;
    expect(fetch).toHaveBeenCalledTimes(1);
  });
});

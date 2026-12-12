import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './http';
import {
  confirmResourceBatch,
  createResourceBatch,
  getResourceBatch,
  retryResourceBatch,
  stopResourceBatch,
  type ResourceBatchCreateInput,
} from './resource-batches';

afterEach(() => vi.unstubAllGlobals());

describe('resource batch transport', () => {
  it('preserves a frozen selection and idempotency key without admitting it', async () => {
    const fetch = vi
      .fn<typeof globalThis.fetch>()
      .mockResolvedValue(Response.json({ id: 'batch-id', rounds: [] }));
    vi.stubGlobal('fetch', fetch);
    const input: ResourceBatchCreateInput = {
      idempotency_key: 'frozen-request-key',
      concurrency: 2,
      items: [
        {
          kind: 'ticket',
          operation_id: 'operation-id',
          target: {
            kind: 'object',
            ref: {
              source_id: 'source-id',
              resource_type: 'user',
              external_id: 'immutable-user-id',
            },
          },
          operation: 'disable',
        },
      ],
    };
    const result = await createResourceBatch('source/name', input);
    expect(result.id).toBe('batch-id');
    expect(fetch).toHaveBeenCalledOnce();
    const [url, options] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/sources/source%2Fname/resources/batches');
    expect(options.method).toBe('POST');
    expect(JSON.parse(options.body as string)).toEqual(input);
  });

  it('restores by ID and sends explicit round and revision for decisions', async () => {
    const fetch = vi
      .fn<typeof globalThis.fetch>()
      .mockImplementation(() => Promise.resolve(Response.json({ id: 'batch' })));
    vi.stubGlobal('fetch', fetch);
    const round = { revision: 3, round_id: 'round' };
    await getResourceBatch('directory', 'batch');
    await confirmResourceBatch('directory', 'batch', round);
    await stopResourceBatch('directory', 'batch', round);
    await retryResourceBatch('directory', 'batch', {
      revision: 4,
      idempotency_key: 'retry-key',
      items: [{ item_id: 'unstarted-item' }],
    });
    expect(fetch.mock.calls.map(([url]) => url)).toEqual([
      '/api/sources/directory/resources/batches/batch',
      '/api/sources/directory/resources/batches/batch/confirm',
      '/api/sources/directory/resources/batches/batch/stop',
      '/api/sources/directory/resources/batches/batch/retry',
    ]);
    for (const [, options] of fetch.mock.calls.slice(1, 3) as [string, RequestInit][]) {
      expect(JSON.parse(options.body as string)).toEqual(round);
    }
  });

  it.each([403, 409])('preserves refusal %s without replaying a write', async (status) => {
    const fetch = vi
      .fn<typeof globalThis.fetch>()
      .mockResolvedValue(new Response('private server detail', { status }));
    vi.stubGlobal('fetch', fetch);
    const result = confirmResourceBatch('directory', 'batch', { revision: 2, round_id: 'round' });
    await expect(result).rejects.toBeInstanceOf(ApiError);
    await expect(result).rejects.toMatchObject({ status });
    await expect(result).rejects.not.toThrow('private server detail');
    expect(fetch).toHaveBeenCalledOnce();
  });
});

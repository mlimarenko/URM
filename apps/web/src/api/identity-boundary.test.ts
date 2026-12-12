import { afterEach, describe, expect, it, vi } from 'vitest';
import { api } from './index';

const id = '550e8400-e29b-41d4-a716-446655440001';
const reply = (value: unknown) =>
  new Response(JSON.stringify(value), { headers: { 'content-type': 'application/json' } });

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('directory identity response boundary', () => {
  it.each([null, '', '   '])('rejects invalid group external identity %s', async (external_id) => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(reply({ items: [{ external_id }] })));
    await expect(api.listSourceGroups('directory')).rejects.toThrow();
  });

  it('preserves the immutable ID and separate locator returned by the source', async () => {
    const item = { external_id: id, locator_dn: 'cn=staff,dc=example' };
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(reply({ items: [item] })));
    await expect(api.listSourceGroups('directory')).resolves.toEqual({ items: [item] });
  });

  it('rejects an account group without an immutable ID', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(
          reply({ accounts: [{ external_id: id, groups: [{ external_id: null }] }] }),
        ),
    );
    await expect(api.getPerson('person')).rejects.toThrow();
  });

  it('rejects an access entry with a blank account ID', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(
          reply({ items: [{ account_external_id: ' ', group_external_id: id, grant: null }] }),
        ),
    );
    await expect(api.listAccess({})).rejects.toThrow();
  });

  it('rejects a grant without a group identity', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(reply({ items: [{ group_external_id: null }], total: 1 })),
    );
    await expect(api.listGrants('person')).rejects.toThrow();
  });

  it('rejects a report row without an account identity', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(
          reply({ items: [{ account_external_id: '', group_external_id: id }], total: 1 }),
        ),
    );
    await expect(api.reportAccessGrants({})).rejects.toThrow();
  });
});

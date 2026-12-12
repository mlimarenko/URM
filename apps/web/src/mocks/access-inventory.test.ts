import { describe, expect, it } from 'vitest';
import { OBSERVED_ACCESS } from '@/test/access-fixtures';
import { matchesAccessSearch } from './access-inventory';

describe('access search with immutable identities', () => {
  it('matches both locators and immutable external IDs', () => {
    const entry = {
      ...OBSERVED_ACCESS,
    };
    expect(matchesAccessSearch(entry, 'UID=A.EXAMPLE')).toBe(true);
    expect(matchesAccessSearch(entry, 'cn=developers')).toBe(true);
    expect(matchesAccessSearch(entry, '550e8400')).toBe(true);
    expect(entry.observed).toBe(true);
  });
});

import { describe, expect, it } from 'vitest';
import { pageFromSearch } from './pagination';

describe('pagination search parameter', () => {
  it.each([2, '2', 1000])('accepts a valid page (%s)', (value) => {
    expect(pageFromSearch(value)).toBe(Number(value));
  });
  it.each([undefined, null, true, 0, 1, -3, '2.5', 'NaN', 'Infinity', Number.MAX_SAFE_INTEGER + 1])(
    'rejects an invalid page (%s)',
    (value) => {
      expect(pageFromSearch(value)).toBeUndefined();
    },
  );
});

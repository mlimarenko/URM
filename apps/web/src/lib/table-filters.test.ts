import { describe, expect, it } from 'vitest';
import {
  encodeTableFilters,
  matchesTableFilter,
  normalizeTableFilters,
  parseTableFilters,
} from './table-filters';

describe('table filter values', () => {
  it('drops empty fields and keys so an absent filter never looks active', () => {
    expect(
      normalizeTableFilters({
        name: { text: '   ' },
        source: { values: [] },
        created: { from: '', to: '  ' },
        empty: {},
        role: { text: ' Admin ', values: ['b', 'a', 'b'] },
      }),
    ).toEqual({ role: { text: 'Admin', values: ['a', 'b'] } });
    expect(normalizeTableFilters(undefined)).toEqual({});
    expect(normalizeTableFilters({ name: {} })).toEqual({});
  });

  it('encodes deterministically and restores the same value from a URL', () => {
    const filters = {
      b: { text: ' x ' },
      a: { values: ['z', 'a'] },
      c: { from: '', to: '' },
    };
    const encoded = encodeTableFilters(filters);
    expect(encoded).toBe('{"a":{"values":["a","z"]},"b":{"text":"x"}}');
    expect(encodeTableFilters({})).toBeUndefined();
    expect(encodeTableFilters({ name: { text: ' ' } })).toBeUndefined();

    const wire = encodeTableFilters({ name: { text: 'Алекс' }, source: { values: ['LDAP'] } });
    if (!wire) throw new Error('A non-empty filter must be encodable');
    expect(parseTableFilters(wire)).toEqual({
      name: { text: 'Алекс' },
      source: { values: ['LDAP'] },
    });
    expect(parseTableFilters(`?filters=${encodeURIComponent(wire)}`)).toEqual({
      name: { text: 'Алекс' },
      source: { values: ['LDAP'] },
    });
    expect(parseTableFilters(new URLSearchParams(`filters=${encodeURIComponent(wire)}`))).toEqual({
      name: { text: 'Алекс' },
      source: { values: ['LDAP'] },
    });
  });

  it('rejects damaged or unbounded search state instead of trusting it', () => {
    expect(parseTableFilters('{"name":')).toEqual({});
    expect(parseTableFilters('[]')).toEqual({});
    expect(parseTableFilters(null)).toEqual({});
    expect(parseTableFilters('{"name":{"text":5,"values":"x","from":2}}')).toEqual({});

    const huge = JSON.stringify({
      name: {
        text: 'x'.repeat(500),
        values: Array.from({ length: 200 }, (_, index) => `value-${String(index)}`),
      },
    });
    const parsed = parseTableFilters(huge);
    expect(parsed.name?.text).toHaveLength(200);
    expect(parsed.name?.values).toHaveLength(100);

    const polluted = parseTableFilters('{"__proto__":{"text":"x"},"name":{"text":"ok"}}');
    expect(polluted.name?.text).toBe('ok');
    expect(Object.getPrototypeOf(polluted)).toBe(Object.prototype);
    expect(Object.getOwnPropertyDescriptor(polluted, '__proto__')?.value).toEqual({ text: 'x' });
  });

  it('matches text, select, date and number values with inclusive bounds', () => {
    expect(matchesTableFilter('Alex Example', { text: 'EXAMPLE' }, 'text')).toBe(true);
    expect(matchesTableFilter(['alpha', 'beta'], { text: 'BET' }, 'text')).toBe(true);
    expect(matchesTableFilter(null, { text: 'x' }, 'text')).toBe(false);

    expect(matchesTableFilter('LDAP', { values: ['AD', 'LDAP'] }, 'select')).toBe(true);
    expect(matchesTableFilter(['LDAP', 'AD'], { values: ['AD'] }, 'select')).toBe(true);
    expect(matchesTableFilter('LDAP', { values: ['AD'] }, 'select')).toBe(false);

    expect(
      matchesTableFilter('2026-01-05T12:00:00Z', { from: '2026-01-01', to: '2026-01-05' }, 'date'),
    ).toBe(true);
    expect(
      matchesTableFilter('2026-01-06T12:00:00Z', { from: '2026-01-01', to: '2026-01-05' }, 'date'),
    ).toBe(false);
    expect(matchesTableFilter('2026-01-05', { from: '2026-01-05', to: '2026-01-05' }, 'date')).toBe(
      true,
    );
    expect(matchesTableFilter('2026-01-05', { from: 'not-a-day' }, 'date')).toBe(false);

    expect(matchesTableFilter(25, { from: '20', to: '25' }, 'number')).toBe(true);
    expect(matchesTableFilter(10, { from: '20' }, 'number')).toBe(false);
    expect(matchesTableFilter('15', { to: '15' }, 'number')).toBe(true);
    expect(matchesTableFilter(15, { from: 'abc' }, 'number')).toBe(false);
    expect(matchesTableFilter(15, {}, 'number')).toBe(true);
  });
});

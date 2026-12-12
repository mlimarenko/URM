import { describe, expect, it } from 'vitest';
import {
  formComparison,
  comparisonMatches,
  initialWhenLiteral,
  whenLiteral,
  whenOperators,
} from './form-comparison';

describe('typed form comparisons', () => {
  it.each([
    ['boolean', 'True', true],
    ['boolean', 'False', false],
    ['boolean', 'true', null],
    ['boolean', '1', null],
    ['number', '1.5', 1.5],
    ['integer', '1.5', null],
    ['string', 'True', 'True'],
    ['string', '1.5', '1.5'],
  ])('parses %s literal %s without crossing scalar types', (type, text, result) => {
    expect(whenLiteral({ name: 'value', secret: false, schema: { type } }, text)).toBe(result);
  });
  const fields = [
    { name: 'title', secret: false, schema: { type: 'string', enum: ['yes', 'no'] } },
    { name: 'count', secret: false, schema: { type: 'integer' } },
    { name: 'enabled', secret: false, schema: { type: 'boolean', enum: [true] } },
    {
      name: 'groups',
      secret: false,
      schema: { type: 'array', items: { type: 'string', enum: ['ops'] } },
    },
    { name: 'credential', secret: true, schema: { type: 'string' } },
  ] as const;
  it('uses typed operators, enum membership and boolean initialization', () => {
    expect(whenOperators(fields[3])).toEqual(['in', 'not in']);
    expect(initialWhenLiteral(fields[2])).toBe('True');
    expect(whenLiteral(fields[0], 'other')).toBeNull();
    expect(whenLiteral(fields[1], '9007199254740993')).toBeNull();
    expect(whenLiteral(fields[1], '1.2')).toBeNull();
    expect(whenLiteral(fields[2], 'False')).toBeNull();
    expect(whenOperators(fields[4])).toEqual([]);
  });
  it.each([
    { field: 'form.title', operator: '==', literal: 'yes' },
    { field: '__title', operator: '==', literal: 'yes' },
    { field: 'title', operator: '>', literal: 'yes' },
    { field: 'title', operator: '==', literal: 'other' },
    { field: 'count', operator: '==', literal: '1' },
    { field: 'count', operator: '==', literal: Infinity },
    { field: 'credential', operator: '==', literal: '' },
    { field: 'groups', operator: '==', literal: 'ops' },
    { field: 'groups', operator: 'in', literal: 'staff' },
    { field: 'title', operator: '==', literal: 'yes', extra: true },
  ])('fails closed on malformed or mistyped annotations %#', (condition) => {
    expect(formComparison(condition, fields)).toBeNull();
  });
  it('rejects secret references anywhere in string literals', () => {
    expect(
      formComparison({ field: 'text', operator: '==', literal: 'prefix secret://value' }, [
        { name: 'text', secret: false, schema: { type: 'string' } },
      ]),
    ).toBeNull();
  });
  it('accepts only the three own annotation members, never an inherited operator', () => {
    const inherited: unknown = Object.assign(Object.create({ operator: '==' }) as object, {
      field: 'title',
      literal: 'yes',
      extra: true,
    });
    expect(formComparison(inherited, fields)).toBeNull();
  });
  it.each(['==', '!=', '>', '>=', '<', '<=', 'in', 'not in'] as const)(
    'absent controllers make %s false',
    (operator) => {
      expect(comparisonMatches({ field: 'controller', operator, literal: 1 }, undefined)).toBe(
        false,
      );
    },
  );
  it('compares membership as literal in the referenced list and numeric ordering', () => {
    expect(comparisonMatches({ field: 'groups', operator: 'in', literal: 'ops' }, ['ops'])).toBe(
      true,
    );
    expect(comparisonMatches({ field: 'groups', operator: 'not in', literal: 'ops' }, [])).toBe(
      true,
    );
    expect(comparisonMatches({ field: 'count', operator: '>=', literal: 2 }, 2)).toBe(true);
  });
});

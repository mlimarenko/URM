import { describe, expect, it } from 'vitest';
import { parseWhen, serializeWhen } from './when-expression';
import { whenOperators, whenLiteral } from '@/components/forms/form-comparison';
import type { RunFormField } from './types';

const fields: RunFormField[] = [
  { name: 'enabled', secret: false, schema: { type: 'boolean' } },
  { name: 'count', secret: false, schema: { type: 'integer' } },
  { name: 'team', secret: false, schema: { type: 'string', enum: ['ops'] } },
  { name: 'teams', secret: false, schema: { type: 'array', items: { type: 'string' } } },
  { name: 'password', secret: true, schema: { type: 'string' } },
  { name: 'text', secret: false, schema: { type: 'string' } },
];

describe('visual when string contract', () => {
  it('rejects lossy numeric text and unsafe integer expressions without rounding', () => {
    for (const type of ['integer', 'number']) {
      const field = { name: 'items', secret: false, schema: { type } };
      expect(whenLiteral(field, '9007199254740993')).toBeNull();
      expect(whenLiteral(field, '-9007199254740993')).toBeNull();
      if (type === 'integer')
        expect(parseWhen('form.items == 9007199254740992', [field])).toBeNull();
      else
        expect(parseWhen('form.items == 9007199254740992', [field])?.literal).toBe(
          9007199254740992,
        );
      expect(parseWhen('form.items == 9007199254740993', [field])).toBeNull();
      expect(whenLiteral(field, '9007199254740991')).toBe(9007199254740991);
      expect(serializeWhen({ field: 'items', operator: '==', literal: 3 })).toBe('form.items == 3');
    }
    expect(
      whenLiteral(
        { name: 'items', secret: false, schema: { type: 'integer' } },
        '9007199254740991.1',
      ),
    ).toBeNull();
    const numeric = { name: 'items', secret: false, schema: { type: 'number' } };
    expect(whenLiteral(numeric, '9007199254740991.1')).toBeNull();
    expect(whenLiteral(numeric, '0.10000000000000001')).toBeNull();
    expect(whenLiteral(numeric, '1.2e1')).toBe(12);
    expect(whenLiteral(numeric, '1.0')).toBe(1);
    expect(whenLiteral(numeric, '10000000000000000')).toBe(10000000000000000);
    const integer = fields[1];
    if (!integer) throw new Error('Missing integer fixture');
    expect(whenLiteral(integer, '1e3')).toBe(1000);
  });
  it.each([
    'form.enabled == True',
    'form.enabled != False',
    'form.count >= 3',
    'form.team == "ops"',
    '"ops" in form.teams',
    '"ops" not in form.teams',
    'form.text != "a\\"b\\\\c"',
  ])('roundtrips bare Jinja without an AST: %s', (value) => {
    const parsed = parseWhen(value, fields);
    expect(parsed).not.toBeNull();
    if (!parsed) throw new Error('Expected representable comparison');
    expect(serializeWhen(parsed)).toBe(value);
  });
  it.each([
    '{{ form.enabled == True }}',
    'form.enabled == true',
    'form.enabled and run.id',
    "form.team == 'ops'",
    'form.password == "secret"',
    'form.count == "3"',
    'form.count == 2.5',
    'form.team > "ops"',
  ])('leaves arbitrary or incompatible syntax untouched in advanced mode: %s', (value) => {
    expect(parseWhen(value, fields)).toBeNull();
  });
  it('offers only schema-appropriate operators', () => {
    const [boolean, numeric, , array] = fields;
    if (!boolean || !numeric || !array) throw new Error('Missing field fixtures');
    expect(whenOperators(boolean)).toEqual(['==', '!=']);
    expect(whenOperators(numeric)).toContain('>=');
    expect(whenOperators(array)).toEqual(['in', 'not in']);
  });
});

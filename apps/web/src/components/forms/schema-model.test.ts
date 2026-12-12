import { describe, expect, it } from 'vitest';
import {
  fieldValue,
  initialFormValues,
  formState,
  parseFormNumber,
  requiredFieldsPresent,
  supportsSchema,
  withDefaults,
} from './schema-model';

const properties = Object.fromEntries([
  ['constructor', { type: 'boolean', title: 'Constructor', default: true }],
  ['__proto__', { type: 'string', title: 'Prototype', default: 'literal' }],
  ['toString', { type: 'integer', title: 'Text conversion', default: 0 }],
]);
const schema = {
  type: 'object',
  properties,
  required: Object.keys(properties),
  additionalProperties: false,
};

describe('conditional form state', () => {
  const conditional = {
    type: 'object',
    required: ['note', 'credential', 'groups'],
    properties: {
      note: {
        type: 'string',
        default: 'fresh',
        'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
      },
      credential: {
        type: 'string',
        writeOnly: true,
        default: 'must-not-inherit',
        'x-urm-visible-if': { field: 'note', operator: '!=', literal: 'no' },
      },
      groups: {
        type: 'array',
        uniqueItems: true,
        items: { type: 'string' },
        'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
      },
      enabled: { type: 'boolean', default: false },
    },
  };
  it('applies dependency defaults rather than presentation order and exempts hidden required fields', () => {
    expect(initialFormValues(conditional)).toEqual({ enabled: false });
    expect(requiredFieldsPresent(conditional, { enabled: false })).toBe(true);
    const state = formState(conditional, { enabled: true });
    expect(state.valid).toBe(true);
    expect(state.values).toEqual({ enabled: true, note: 'fresh', groups: [] });
    expect([...state.visible]).toEqual(['enabled', 'note', 'credential', 'groups']);
    expect(requiredFieldsPresent(conditional, state.values)).toBe(false);
    expect(requiredFieldsPresent(conditional, { ...state.values, credential: 'raw' })).toBe(true);
  });
  it('requires a conditional field only while its predicate matches current values', () => {
    const requirement = {
      type: 'object',
      required: ['enabled', 'reason'],
      properties: {
        enabled: { type: 'boolean', default: false },
        reason: {
          type: 'string',
          'x-urm-required-if': { field: 'enabled', operator: '==', literal: true },
        },
      },
    };
    expect(requiredFieldsPresent(requirement, { enabled: false })).toBe(true);
    expect(requiredFieldsPresent(requirement, { enabled: false, reason: 'why' })).toBe(true);
    expect(requiredFieldsPresent(requirement, { enabled: true })).toBe(false);
    expect(requiredFieldsPresent(requirement, { enabled: true, reason: 'why' })).toBe(true);
    // The annotation narrows `required` and never hides the field.
    expect([...formState(requirement, { enabled: false }).visible]).toEqual(['enabled', 'reason']);
  });
  it('keeps a property literally named __proto__ as an own answer in a conditional form', () => {
    const protoSchema = {
      type: 'object',
      required: [],
      properties: Object.fromEntries([
        ['__proto__', { type: 'string', default: 'kept' }],
        ['enabled', { type: 'boolean' }],
        [
          'note',
          {
            type: 'string',
            'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
          },
        ],
      ]),
    };
    const state = formState(protoSchema, {});
    expect(Object.hasOwn(state.values, '__proto__')).toBe(true);
    expect(fieldValue(state.values, '__proto__')).toBe('kept');
    const supplied = formState(
      protoSchema,
      Object.fromEntries([
        ['__proto__', 'edited'],
        ['enabled', true],
      ]),
    );
    expect(Object.hasOwn(supplied.values, '__proto__')).toBe(true);
    expect(fieldValue(supplied.values, '__proto__')).toBe('edited');
  });
  it('drops hidden supplied values and makes negative comparisons on hidden controllers false', () => {
    expect(
      formState(conditional, {
        enabled: false,
        note: 'cached',
        credential: 'sensitive',
        groups: ['ops'],
      }).values,
    ).toEqual({ enabled: false });
    expect(
      formState(conditional, { enabled: true, note: 'supplied', credential: 'raw' }).values,
    ).toEqual({ enabled: true, note: 'supplied', credential: 'raw', groups: [] });
  });
  it('rejects cycles, self references, missing and secret controllers at the schema boundary', () => {
    for (const field of ['note', 'credential', 'missing']) {
      expect(
        supportsSchema({
          ...conditional,
          properties: {
            ...conditional.properties,
            note: { type: 'string', 'x-urm-visible-if': { field, operator: '==', literal: '' } },
          },
        }),
      ).toBe(false);
    }
    expect(
      supportsSchema({
        ...conditional,
        properties: {
          ...conditional.properties,
          enabled: {
            type: 'boolean',
            'x-urm-visible-if': { field: 'note', operator: '==', literal: 'fresh' },
          },
        },
      }),
    ).toBe(false);
    expect(supportsSchema(conditional)).toBe(true);
  });
  it('evaluates list membership in dependency order and never negates an absent controller', () => {
    const schema = {
      type: 'object',
      properties: {
        included: {
          type: 'boolean',
          'x-urm-visible-if': { field: 'groups', operator: 'in', literal: 'ops' },
        },
        excluded: {
          type: 'boolean',
          'x-urm-visible-if': { field: 'groups', operator: 'not in', literal: 'ops' },
        },
        groups: {
          type: 'array',
          uniqueItems: true,
          items: { type: 'string', enum: ['ops', 'staff'] },
          default: ['ops'],
          'x-urm-visible-if': { field: 'count', operator: '>', literal: 0 },
        },
        count: { type: 'integer', default: 1 },
      },
    };
    expect(initialFormValues(schema)).toEqual({ count: 1, groups: ['ops'], included: false });
    expect(formState(schema, { count: 1, groups: [] }).values).toEqual({
      count: 1,
      groups: [],
      excluded: false,
    });
    expect(formState(schema, { count: 0, groups: ['staff'], excluded: true }).values).toEqual({
      count: 0,
    });
  });
});

describe('JSON property ownership', () => {
  it.each([
    '9007199254740993',
    '0.10000000000000001',
    '1e309',
    '1e-400',
    '',
    ' ',
    '0x10',
    'NaN',
    'Infinity',
  ])('rejects lossy or nondecimal numeric input %j', (raw) => {
    expect(parseFormNumber(raw, 'number')).toBeNull();
    expect(parseFormNumber(raw, 'integer')).toBeNull();
  });
  it.each<[string, number]>([
    ['0.1', 0.1],
    ['0.125', 0.125],
    ['1e3', 1000],
    ['1.2300e2', 123],
    ['0', 0],
    [String(Number.MIN_SAFE_INTEGER), Number.MIN_SAFE_INTEGER],
    [String(Number.MAX_SAFE_INTEGER), Number.MAX_SAFE_INTEGER],
  ])('preserves round-trip decimal %s', (raw, expected) => {
    expect(parseFormNumber(raw, 'number')).toBe(expected);
    expect(parseFormNumber(raw, 'integer')).toBe(Number.isInteger(expected) ? expected : null);
  });
  it('accepts exact large number-kind values without widening integer schemas', () => {
    expect(parseFormNumber('10000000000000000', 'number')).toBe(1e16);
    expect(parseFormNumber('10000000000000000', 'integer')).toBeNull();
    expect(parseFormNumber('1.0', 'integer')).toBe(1);
  });
  it('initializes required nonsecret zero-minimum lists without creating optional answers or schema defaults', () => {
    const list = { type: 'array', items: { type: 'string' }, uniqueItems: true, maxItems: 0 };
    const schema = {
      type: 'object',
      properties: {
        required: list,
        optional: list,
        positive: { ...list, minItems: 1, maxItems: 2 },
        secret: { ...list, writeOnly: true },
        secretItem: { ...list, items: { type: 'string', format: 'password' } },
      },
      required: ['required', 'positive', 'secret', 'secretItem'],
    };
    expect(initialFormValues(schema)).toEqual({ required: [] });
    expect(list).not.toHaveProperty('default');
  });
  it('materializes defaults for valid keys that also name Object prototype members', () => {
    const value = withDefaults(schema, {});
    expect(Object.getPrototypeOf(value)).toBe(Object.prototype);
    for (const [name, property] of Object.entries(properties)) {
      expect(Object.hasOwn(value, name)).toBe(true);
      expect(value[name]).toBe(property.default);
    }
  });
  it('does not count inherited prototype members as supplied required inputs', () => {
    expect(requiredFieldsPresent(schema, {})).toBe(false);
    expect(requiredFieldsPresent(schema, withDefaults(schema, {}))).toBe(true);
  });
  it('does not resolve an undeclared local definition through Object.prototype', () => {
    expect(
      supportsSchema({
        type: 'object',
        $defs: {},
        properties: { flag: { $ref: '#/$defs/__proto__', type: 'boolean' } },
      }),
    ).toBe(false);
  });
});

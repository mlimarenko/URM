import { describe, expect, it } from 'vitest';
import {
  formFieldTitle,
  launchFormAnswers,
  launchFormFields,
  missingFormFields,
  graphLiterals,
  copyGraphLiteral,
} from './launch-form-model';
import { newFormField } from './form-editor-model';
import { initialFormValues } from './schema-model';

const schema = {
  type: 'object',
  properties: {
    enabled: { type: 'boolean' },
    count: { type: 'number', default: 0 },
    token: { type: 'string', format: 'password', writeOnly: true, default: 'not-an-answer' },
    title: { type: 'string' },
  },
  required: ['enabled', 'count', 'title'],
};

describe('launch form answers', () => {
  it.each([
    ['a@b.c', true],
    ['a@b..c', true],
    ['a@b.c.d', true],
    ['a@b.', false],
    ['a@.c', false],
    ['a@@b.c', false],
    ['a b@c.d', false],
    [`a@b${'.'.repeat(10_000)}`, false],
    ['{{ form.mail }}', false],
  ])(
    'copies email literals with the same dot semantics and rejects expressions: %s',
    (value, accepted) => {
      const field = { ...newFormField(), name: 'mail', title: 'Mail', kind: 'email' as const };
      const copied = copyGraphLiteral(field, { id: 'mail', label: 'Mail', value }, 'default');
      expect(copied !== null).toBe(accepted);
    },
  );
  it('rejects unsafe manifest/copy integers but accepts safe limits and ordinary number fractions', () => {
    const integer = { ...newFormField(), name: 'count', title: 'Count', kind: 'integer' as const };
    for (const value of [Number('9007199254740993'), Number('-9007199254740993'), 1.5]) {
      expect(
        copyGraphLiteral(integer, { id: 'count', label: 'Count', value }, 'default'),
      ).toBeNull();
    }
    for (const value of [Number.MIN_SAFE_INTEGER, 0, Number.MAX_SAFE_INTEGER]) {
      expect(
        copyGraphLiteral(integer, { id: 'count', label: 'Count', value }, 'default'),
      ).toMatchObject({ defaultValue: String(value) });
    }
    expect(
      copyGraphLiteral(
        { ...integer, kind: 'number' },
        { id: 'price', label: 'Price', value: 1.5 },
        'default',
      ),
    ).toMatchObject({ defaultValue: '1.5' });
    const body = {
      schema_version: 1 as const,
      start: 'action',
      nodes: [
        {
          id: 'action',
          type: 'action' as const,
          action: 'example',
          inputs: { unsafe: Number('9007199254740993'), safe: Number.MAX_SAFE_INTEGER, price: 1.5 },
        },
      ],
      edges: [],
    };
    expect(
      graphLiterals(body, [
        {
          name: 'example',
          package: 'test',
          content_digest: 'digest',
          form_check: false,
          provider_kinds: [],
          inputs_schema: {
            type: 'object',
            properties: {
              unsafe: { type: 'integer' },
              safe: { type: 'integer' },
              price: { type: 'number' },
            },
          },
        },
      ]).map((literal) => literal.id),
    ).toEqual(['action.safe', 'action.price']);
  });
  it('copies only explicit safe manifest literals and ignores secrets, expressions and nested values', () => {
    const literals = graphLiterals(
      {
        schema_version: 1,
        start: 'action',
        nodes: [
          {
            id: 'action',
            type: 'action',
            action: 'example',
            inputs: {
              count: 0,
              password: 'private',
              unknown: 'ignored',
              binding: '{{ form.count }}',
              groups: ['staff'],
              object: { nested: 'secret://private' },
            },
          },
          {
            id: 'set',
            type: 'set',
            values: {
              enabled: false,
              groups: [],
              secret: ['secret://private'],
              output: '{{ output.future }}',
              nested: ['safe', ['hidden']],
            },
          },
        ],
        edges: [],
      },
      [
        {
          name: 'example',
          description: 'Create account',
          package: 'test',
          content_digest: 'digest',
          form_check: false,
          provider_kinds: [],
          inputs_schema: {
            type: 'object',
            properties: {
              count: { type: 'integer' },
              password: { type: 'string', writeOnly: true },
              groups: { type: 'array', items: { type: 'string' } },
              binding: { type: 'string' },
              object: { type: 'object' },
            },
          },
        },
      ],
    );
    expect(literals.map((literal) => literal.id)).toEqual([
      'action.count',
      'action.groups',
      'set.enabled',
      'set.groups',
    ]);
    expect(literals.map((literal) => literal.label)).toEqual([
      'Create account · count',
      'Create account · groups',
      'Присваивание · enabled',
      'Присваивание · groups',
    ]);
    const integer = { ...newFormField(), name: 'count', title: 'Count', kind: 'integer' as const };
    const count = literals[0];
    const groups = literals[1];
    const enabled = literals[2];
    const empty = literals[3];
    if (!count || !groups || !enabled || !empty) throw new Error('Literal missing');
    expect(copyGraphLiteral(integer, count, 'default')).toMatchObject({
      hasDefault: true,
      defaultValue: '0',
    });
    expect(copyGraphLiteral(integer, enabled, 'default')).toBeNull();
    const list = { ...newFormField(), name: 'groups', title: 'Groups', kind: 'list' as const };
    expect(copyGraphLiteral(list, empty, 'default')).toMatchObject({
      hasDefault: true,
      listDefault: [],
    });
    expect(copyGraphLiteral(list, groups, 'choices')).toMatchObject({ options: 'staff' });
    expect(copyGraphLiteral({ ...list, kind: 'secret' }, groups, 'default')).toBeNull();
  });
  it('uses the selected language for unnamed set labels and preserves author names', () => {
    expect(
      graphLiterals(
        {
          schema_version: 1,
          start: 'set',
          nodes: [
            { id: 'set', type: 'set', values: { enabled: false } },
            { id: 'named', type: 'set', name: 'Prepare account', values: { count: 0 } },
          ],
          edges: [],
        },
        [],
        'en',
      ).map((literal) => literal.label),
    ).toEqual(['Set · enabled', 'Prepare account · count']);
  });
  it('uses human field titles in missing-answer guidance without reading inherited members', () => {
    expect(formFieldTitle({ properties: { count: { title: 'Count' } } }, 'count')).toBe('Count');
    expect(formFieldTitle({ properties: {} }, 'constructor')).toBe('constructor');
    expect(formFieldTitle(undefined, 'missing')).toBe('missing');
  });
  it('keeps false and zero while omitting secret defaults and absent optional text', () => {
    expect(initialFormValues(schema)).toEqual({ enabled: false, count: 0 });
    expect(missingFormFields(schema, { enabled: false, count: 0, title: 'Ready' })).toEqual([]);
    expect(missingFormFields(schema, { title: '' })).toEqual(['enabled', 'count']);
  });

  it('sends scalar types without coercion and omits an erased number', () => {
    expect(
      launchFormAnswers({ enabled: false, count: 0, title: '', optional: undefined }, schema),
    ).toEqual({ enabled: false, count: 0, title: '' });
  });
  it('submits only visible answers and validates only their required fields', () => {
    const conditional = {
      type: 'object',
      required: ['credential'],
      properties: {
        enabled: { type: 'boolean', default: false },
        credential: {
          type: 'string',
          writeOnly: true,
          'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
        },
      },
    };
    expect(missingFormFields(conditional, { enabled: false })).toEqual([]);
    expect(missingFormFields(conditional, { enabled: true })).toEqual(['credential']);
    expect(launchFormAnswers({ enabled: false, credential: 'discard' }, conditional)).toEqual({
      enabled: false,
    });
    expect(launchFormAnswers({ enabled: true, credential: 'send' }, conditional)).toEqual({
      enabled: true,
      credential: 'send',
    });
  });

  it('requires a conditional field only while its predicate matches', () => {
    const conditional = {
      type: 'object',
      required: ['notify_source'],
      properties: {
        notify_email: { type: 'string', default: '' },
        notify_source: {
          type: 'string',
          'x-urm-required-if': { field: 'notify_email', operator: '!=', literal: '' },
        },
      },
    };
    expect(missingFormFields(conditional, { notify_email: '' })).toEqual([]);
    expect(missingFormFields(conditional, { notify_email: 'ops@example.org' })).toEqual([
      'notify_source',
    ]);
  });

  it('preserves empty and populated string arrays without coercion', () => {
    expect(launchFormAnswers({ empty: [], groups: ['ops', 'staff'] }, schema)).toEqual({
      empty: [],
      groups: ['ops', 'staff'],
    });
    expect(launchFormAnswers({ nested: [['ops']] }, schema)).toBeNull();
    expect(launchFormAnswers({ mixed: ['ops', false] }, schema)).toBeNull();
    expect(launchFormAnswers({ duplicates: ['ops', 'ops'] }, schema)).toBeNull();
    expect(launchFormAnswers({ private: ['secret://hidden'] }, schema)).toBeNull();
  });
  it.each([null, {}, Number.NaN, Number.POSITIVE_INFINITY])(
    'rejects unsupported answer %s',
    (value) => {
      expect(launchFormAnswers({ invalid: value }, schema)).toBeNull();
    },
  );

  it('uses only the schema to expose declared fields and classify secrets', () => {
    expect(launchFormFields(schema)).toEqual([
      { name: 'enabled', secret: false },
      { name: 'count', secret: false },
      { name: 'token', secret: true },
      { name: 'title', secret: false },
    ]);
    expect(launchFormFields(undefined)).toEqual([]);
  });
});

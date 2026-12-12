import { describe, expect, it, vi } from 'vitest';
import { supportsSchema } from './schema-model';
import {
  changeFieldKind,
  emptyFormDraft,
  formDraftFromSchema,
  formDraftProblem,
  formSchemaFromDraft,
  newFormField,
  updateFormField,
  visibilityControllers,
  type FormFieldKind,
} from './form-editor-model';

function numericDefaultDraft(kind: 'number' | 'integer', defaultValue: string) {
  const identity =
    kind === 'number' ? { name: 'price', title: 'Price' } : { name: 'count', title: 'Count' };
  return {
    title: 'Form',
    description: '',
    fields: [{ ...newFormField(), ...identity, kind, hasDefault: true, defaultValue }],
  };
}

describe('catalog form authoring', () => {
  it('round-trips typed visibility and atomically renames controller references', () => {
    const schema = {
      type: 'object',
      title: 'Conditional',
      properties: {
        count: { type: 'integer' },
        note: {
          type: 'string',
          'x-urm-visible-if': { field: 'count', operator: '>=', literal: 2 },
        },
      },
    };
    const draft = formDraftFromSchema(schema);
    expect(formSchemaFromDraft(draft).properties).toEqual({
      count: { type: 'integer', title: 'count' },
      note: { ...schema.properties.note, title: 'note' },
    });
    const controller = draft.fields[0];
    if (!controller) throw new Error('Missing controller fixture');
    const renamed = updateFormField(draft, controller, { ...controller, name: 'amount' });
    expect(renamed.fields[1]?.visibleIf).toEqual({ field: 'amount', operator: '>=', literal: 2 });
    expect(formDraftProblem(renamed)).toBeNull();
    const duplicate = updateFormField(draft, controller, { ...controller, name: 'note' });
    expect(duplicate.fields[1]?.visibleIf).toEqual(draft.fields[1]?.visibleIf);
    expect(formDraftProblem(duplicate)).toBe('duplicate');
    const erased = updateFormField(draft, controller, { ...controller, name: '' });
    expect(erased.fields[1]?.visibleIf).toEqual(draft.fields[1]?.visibleIf);
    const erasedController = erased.fields[0];
    if (!erasedController) throw new Error('Missing erased controller fixture');
    const completed = updateFormField(erased, erasedController, {
      ...erasedController,
      name: 'total',
    });
    expect(completed.fields[1]?.visibleIf).toEqual({ field: 'total', operator: '>=', literal: 2 });
    expect(formDraftProblem(completed)).toBeNull();
  });
  it('retains invalid conditions after controller deletion, type and enum edits and blocks apply', () => {
    const draft = formDraftFromSchema({
      type: 'object',
      title: 'Conditional',
      properties: {
        choice: { type: 'string', enum: ['yes', 'no'] },
        note: {
          type: 'string',
          'x-urm-visible-if': { field: 'choice', operator: '==', literal: 'yes' },
        },
      },
    });
    const controller = draft.fields[0];
    const target = draft.fields[1];
    if (!controller || !target) throw new Error('Missing visibility fixtures');
    for (const fields of [
      draft.fields.slice(1),
      [changeFieldKind(controller, 'checkbox'), target],
      [{ ...controller, options: 'no' }, target],
    ]) {
      const changed = { ...draft, fields };
      expect(changed.fields.at(-1)?.visibleIf).toEqual(draft.fields[1]?.visibleIf);
      expect(formDraftProblem(changed)).toBe('visibility');
    }
  });
  it('excludes secrets, self and cycle-producing controller choices', () => {
    const draft = formDraftFromSchema({
      type: 'object',
      title: 'Conditional',
      properties: {
        enabled: { type: 'boolean' },
        note: {
          type: 'string',
          'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
        },
        credential: { type: 'string', writeOnly: true },
      },
    });
    const controller = draft.fields[0];
    const target = draft.fields[1];
    if (!controller || !target) throw new Error('Missing visibility fixtures');
    expect(visibilityControllers(draft, controller).map((field) => field.name)).toEqual([]);
    expect(visibilityControllers(draft, target).map((field) => field.name)).toEqual(['enabled']);
  });
  it('keeps a historical reserved-name field editable and renderable in a conditional form', () => {
    expect(
      formDraftProblem(
        formDraftFromSchema({
          type: 'object',
          title: 'Historical',
          properties: { __note: { type: 'string' }, enabled: { type: 'boolean' } },
        }),
      ),
    ).toBeNull();
    const schema = {
      type: 'object',
      title: 'Conditional',
      properties: {
        enabled: { type: 'boolean' },
        __secretish: { type: 'string' },
        note: {
          type: 'string',
          'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
        },
      },
    };
    const conditional = formDraftFromSchema(schema);
    // A non-controller dunder property must not invalidate an otherwise valid
    // conditional form: it stays editable and renderable, only un-offerable.
    expect(formDraftProblem(conditional)).toBeNull();
    expect(supportsSchema(schema)).toBe(true);
    const target = conditional.fields[2];
    if (!target) throw new Error('Missing visibility fixtures');
    expect(visibilityControllers(conditional, target).map((field) => field.name)).toEqual([
      'enabled',
    ]);
  });
  it.each(['9007199254740993', '0.10000000000000001'])(
    'rejects lossy number default %s without a rounded preview default',
    (defaultValue) => {
      const draft = numericDefaultDraft('number', defaultValue);
      expect(formDraftProblem(draft)).toBe('default');
      expect(JSON.stringify(formSchemaFromDraft(draft))).not.toContain('default');
    },
  );
  it.each<[string, number]>([
    ['0.1', 0.1],
    ['0.125', 0.125],
    ['1e3', 1000],
    ['10000000000000000', 1e16],
  ])('preserves exact number default %s', (defaultValue, expected) => {
    const draft = numericDefaultDraft('number', defaultValue);
    expect(formDraftProblem(draft)).toBeNull();
    expect(formSchemaFromDraft(draft)).toMatchObject({
      properties: { price: { default: expected } },
    });
  });
  it.each(['9007199254740993', '-9007199254740993'])(
    'rejects unsafe integer default %s without serializing a rounded preview default',
    (defaultValue) => {
      const draft = numericDefaultDraft('integer', defaultValue);
      expect(formDraftProblem(draft)).toBe('default');
      expect(formSchemaFromDraft(draft)).toMatchObject({
        properties: { count: { type: 'integer' } },
      });
      expect(JSON.stringify(formSchemaFromDraft(draft))).not.toContain('default');
    },
  );
  it.each([String(Number.MIN_SAFE_INTEGER), '0', String(Number.MAX_SAFE_INTEGER)])(
    'preserves safe integer default %s',
    (defaultValue) => {
      const draft = numericDefaultDraft('integer', defaultValue);
      expect(formDraftProblem(draft)).toBeNull();
      expect(formSchemaFromDraft(draft)).toMatchObject({
        properties: { count: { default: Number(defaultValue) } },
      });
    },
  );
  it.each(['\u0001', '\u007f', '\u0085', '\u009f'])(
    'rejects Unicode control %j in enum labels',
    (control) => {
      const field = {
        ...newFormField(),
        name: 'choice',
        title: 'Choice',
        kind: 'select' as const,
        options: 'alpha',
        optionLabels: `Alpha${control}label`,
      };
      expect(formDraftProblem({ title: 'Form', description: '', fields: [field] })).toBe('options');
    },
  );
  it('round-trips bounded list choices, labels, empty defaults and author order', () => {
    const schema = {
      type: 'object',
      title: 'Form',
      properties: {
        groups: {
          type: 'array',
          title: 'Groups',
          uniqueItems: true,
          minItems: 0,
          maxItems: 2,
          items: {
            type: 'string',
            enum: ['staff', 'ops'],
            'x-urm-enum-labels': ['Staff', 'Operations'],
          },
          default: [],
        },
        enabled: { type: 'boolean', title: 'Enabled', default: false },
      },
      required: ['groups'],
      additionalProperties: false,
      'x-urm-order': ['enabled', 'groups'],
    };
    const draft = formDraftFromSchema(schema);
    expect(draft.fields.map((field) => field.name)).toEqual(['enabled', 'groups']);
    expect(formDraftProblem(draft)).toBeNull();
    expect(formSchemaFromDraft(draft)).toEqual(schema);
    const list = draft.fields[1];
    if (!list) throw new Error('List field missing');
    for (const change of [
      { minItems: '-1' },
      { maxItems: '101' },
      { minItems: '3', maxItems: '2' },
      { listDefault: ['ops', 'ops'] },
      { listDefault: ['unknown'] },
      { options: 'secret://private' },
      { optionLabels: 'Only one' },
    ]) {
      expect(formDraftProblem({ ...draft, fields: [{ ...list, ...change }] })).not.toBeNull();
    }
  });
  it('creates distinct editor-only keys without secure-context crypto APIs', () => {
    vi.stubGlobal('crypto', {});
    try {
      const first = newFormField();
      const second = newFormField();
      const loaded = formDraftFromSchema({ properties: { login: { type: 'string' } } });
      expect(new Set([first.uiKey, second.uiKey, loaded.fields[0]?.uiKey]).size).toBe(3);
      expect(
        JSON.stringify(formSchemaFromDraft({ title: 'Form', description: '', fields: [first] })),
      ).not.toContain(first.uiKey);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it.each<[FormFieldKind, string, string, unknown]>([
    ['text', 'value', 'string', 'value'],
    ['email', 'person@example.org', 'string', 'person@example.org'],
    ['date', '2026-10-03', 'string', '2026-10-03'],
    ['select', 'alpha', 'string', 'alpha'],
    ['checkbox', 'true', 'boolean', true],
    ['number', '1.5', 'number', 1.5],
    ['integer', '2', 'integer', 2],
  ])('preserves the %s property type and default', (kind, defaultValue, type, expected) => {
    const field = {
      ...newFormField(),
      name: '_value2',
      title: 'Value',
      kind,
      hasDefault: true,
      defaultValue,
      options: 'alpha\nbeta',
    };
    const draft = { title: 'Form', description: '', fields: [field] };
    expect(formDraftProblem(draft)).toBeNull();
    expect(formSchemaFromDraft(draft)).toMatchObject({
      properties: { _value2: { type, default: expected } },
    });
  });

  it('preserves the first field problem before checking later duplicate names', () => {
    const field = { ...newFormField(), name: 'value', title: '' };
    expect(formDraftProblem({ title: 'Form', description: '', fields: [field, field] })).toBe(
      'field-title',
    );
  });

  it('keeps boolean false and numeric zero as typed defaults', () => {
    const draft = {
      ...emptyFormDraft(),
      title: 'Form',
      fields: [
        {
          ...newFormField(),
          name: 'enabled',
          title: 'Enabled',
          kind: 'checkbox' as const,
          hasDefault: true,
          defaultValue: 'false',
          required: true,
        },
        {
          ...newFormField(),
          name: 'count',
          title: 'Count',
          kind: 'integer' as const,
          hasDefault: true,
          defaultValue: '0',
        },
      ],
    };
    expect(formDraftProblem(draft)).toBeNull();
    expect(formSchemaFromDraft(draft)).toMatchObject({
      properties: { enabled: { default: false }, count: { default: 0 } },
      required: ['enabled'],
    });
  });
  it('does not allow duplicate technical field names or invalid numeric defaults', () => {
    const field = { ...newFormField(), name: 'value', title: 'Value' };
    expect(formDraftProblem({ title: 'Form', description: '', fields: [field, field] })).toBe(
      'duplicate',
    );
    expect(
      formDraftProblem({
        title: 'Form',
        description: '',
        fields: [{ ...field, kind: 'number', hasDefault: true, defaultValue: 'oops' }],
      }),
    ).toBe('default');
  });
  it('drops a previous default when changing type to secret, including stale base data', () => {
    const field = {
      ...newFormField(),
      name: 'token',
      title: 'Token',
      hasDefault: true,
      defaultValue: 'must-not-persist',
      base: { default: 'must-not-persist' },
    };
    const changed = changeFieldKind(field, 'secret');
    expect(changed.hasDefault).toBe(false);
    const schema = formSchemaFromDraft({ title: 'Form', description: '', fields: [changed] });
    expect(JSON.stringify(schema)).not.toContain('must-not-persist');
    expect(schema).toMatchObject({
      properties: { token: { writeOnly: true, format: 'password' } },
    });
  });
  it('round-trips valid published schema constraints without silently dropping them', () => {
    const schema = {
      type: 'object',
      title: 'Form',
      properties: {
        count: { title: 'Count', type: 'integer', minimum: 0, maximum: 20, default: 0 },
      },
      required: ['count'],
      additionalProperties: false,
      'x-urm-order': ['count'],
    };
    expect(formSchemaFromDraft(formDraftFromSchema(schema))).toEqual(schema);
  });

  it.each([
    { format: 'email', writeOnly: true },
    { format: 'date', writeOnly: true },
    { writeOnly: true },
    { format: 'password' },
    { format: 'password', writeOnly: false },
    { format: 'password', writeOnly: true },
  ])('preserves accepted secret constraints and markers %j through edits', (markers) => {
    const property = {
      type: 'string',
      title: 'Private value',
      minLength: 1,
      maxLength: 100,
      ...markers,
    };
    const schema = {
      type: 'object',
      title: 'Form',
      properties: { private_value: property },
      required: ['private_value'],
      additionalProperties: false,
      'x-urm-order': ['private_value'],
    };
    const draft = formDraftFromSchema(schema);
    expect(draft.fields[0]?.kind).toBe('secret');
    expect(formSchemaFromDraft(draft)).toEqual(schema);
    const renamed = {
      ...draft,
      fields: draft.fields.map((field) => ({ ...field, title: 'Renamed' })),
    };
    expect(formSchemaFromDraft(renamed)).toEqual({
      ...schema,
      properties: { private_value: { ...property, title: 'Renamed' } },
    });
    const reselected = {
      ...draft,
      fields: draft.fields.map((field) => changeFieldKind(field, 'secret')),
    };
    expect(formSchemaFromDraft(reselected)).toEqual(schema);
    const converted = {
      ...draft,
      fields: draft.fields.map((field) => changeFieldKind(field, 'text')),
    };
    expect(formSchemaFromDraft(converted)).toEqual({
      ...schema,
      properties: { private_value: { type: 'string', title: 'Private value' } },
    });
  });

  it('preserves the exact literal values of externally authored choices', () => {
    const schema = {
      type: 'object',
      title: 'Form',
      properties: {
        choice: { title: 'Choice', type: 'string', enum: [' alpha ', 'beta'], default: ' alpha ' },
      },
      required: [],
      additionalProperties: false,
      'x-urm-order': ['choice'],
    };
    const draft = formDraftFromSchema(schema);
    expect(formDraftProblem(draft)).toBeNull();
    expect(formSchemaFromDraft(draft)).toEqual(schema);
  });
  it('refuses an empty selection or a default outside its options', () => {
    const field = {
      ...newFormField(),
      name: 'choice',
      title: 'Choice',
      kind: 'select' as const,
      options: '',
    };
    const draft = { title: 'Form', description: '', fields: [field] };
    expect(formDraftProblem(draft)).toBe('options');
    expect(
      formDraftProblem({
        ...draft,
        fields: [{ ...field, options: 'a\nb', hasDefault: true, defaultValue: 'c' }],
      }),
    ).toBe('default');
  });
});

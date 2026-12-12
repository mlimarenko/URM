import {
  schemaObject,
  orderedProperties,
  enumLabels,
  safeFormLiteral,
  parseFormNumber,
  formState,
  type JsonObject,
} from './schema-model';
import type { MessageKey } from '@/i18n/messages';
import { whenOperators, type ComparisonField } from './form-comparison';

export type FormFieldKind =
  'text' | 'email' | 'date' | 'secret' | 'select' | 'checkbox' | 'number' | 'integer' | 'list';

export interface FormFieldDraft {
  uiKey: string;
  name: string;
  /** Last accepted unique name; invalid intermediate edits do not orphan references. */
  referenceName: string;
  title: string;
  description: string;
  kind: FormFieldKind;
  required: boolean;
  hasDefault: boolean;
  defaultValue: string;
  options: string;
  optionLabels: string;
  listDefault: string[];
  minItems: string;
  maxItems: string;
  /** Kept even when invalid, so controller edits cannot silently erase a condition. */
  visibleIf: unknown;
  /** Retain validated constraints when editing a schema authored through the API. */
  base: JsonObject;
}

export interface FormDraft {
  title: string;
  description: string;
  fields: FormFieldDraft[];
}

export const FORM_FIELD_LIMIT = 100;
export const FORM_NAME_PATTERN = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const FIELD_NAME_PATTERN = /^[A-Za-z_]\w*$/;
// Editor identity only: never serialized or used as a secret/security token.
let nextFieldKey = 0;

export function emptyFormDraft(): FormDraft {
  return { title: '', description: '', fields: [] };
}

export function newFormField(): FormFieldDraft {
  nextFieldKey += 1;
  return {
    uiKey: `field-${String(nextFieldKey)}`,
    name: '',
    referenceName: '',
    title: '',
    description: '',
    kind: 'text',
    required: false,
    hasDefault: false,
    defaultValue: '',
    options: '',
    optionLabels: '',
    listDefault: [],
    minItems: '',
    maxItems: '',
    visibleIf: undefined,
    base: {},
  };
}

export function changeFieldKind(field: FormFieldDraft, kind: FormFieldKind): FormFieldDraft {
  if (field.kind === kind) return field;
  return {
    ...field,
    kind,
    base: {},
    options: '',
    optionLabels: '',
    hasDefault: false,
    defaultValue: '',
    listDefault: [],
    minItems: '',
    maxItems: '',
  };
}

function fieldKind(field: JsonObject): FormFieldKind {
  if (field.type === 'array') return 'list';
  if (field.type === 'boolean') return 'checkbox';
  if (field.type === 'number') return 'number';
  if (field.type === 'integer') return 'integer';
  if (field.writeOnly === true || field.format === 'password') return 'secret';
  if (Array.isArray(field.enum)) return 'select';
  if (field.format === 'email') return 'email';
  if (field.format === 'date') return 'date';
  return 'text';
}

function defaultText(value: unknown): string {
  if (value === undefined) return '';
  if (typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean')
    return String(value);
  throw new Error('Unsupported form default');
}

export function formDraftFromSchema(schema: unknown): FormDraft {
  const root = schemaObject(schema) ?? {};
  const properties = schemaObject(root.properties) ?? {};
  const required = Array.isArray(root.required) ? root.required : [];
  return {
    title: typeof root.title === 'string' ? root.title : '',
    description: typeof root.description === 'string' ? root.description : '',
    fields: orderedProperties({ ...root, properties }).map(([name, value]) => {
      const field = schemaObject(value) ?? {};
      const choices = field.type === 'array' ? (schemaObject(field.items) ?? {}) : field;
      const secret = field.writeOnly === true || field.format === 'password';
      return {
        ...newFormField(),
        name,
        referenceName: name,
        title: typeof field.title === 'string' ? field.title : name,
        description: typeof field.description === 'string' ? field.description : '',
        kind: fieldKind(field),
        required: required.includes(name),
        hasDefault: !secret && Object.hasOwn(field, 'default'),
        defaultValue: secret || field.type === 'array' ? '' : defaultText(field.default),
        listDefault:
          !secret && Array.isArray(field.default)
            ? field.default.filter((item): item is string => typeof item === 'string')
            : [],
        options: !secret && Array.isArray(choices.enum) ? choices.enum.join('\n') : '',
        optionLabels: !secret ? (enumLabels(choices)?.join('\n') ?? '') : '',
        minItems: typeof field.minItems === 'number' ? String(field.minItems) : '',
        maxItems: typeof field.maxItems === 'number' ? String(field.maxItems) : '',
        visibleIf: field['x-urm-visible-if'],
        base: field,
      };
    }),
  };
}

export function fieldOptions(field: FormFieldDraft): string[] {
  const original = field.kind === 'list' ? schemaObject(field.base.items)?.enum : field.base.enum;
  if (
    Array.isArray(original) &&
    original.every((value): value is string => typeof value === 'string') &&
    original.join('\n') === field.options
  )
    return [...original];
  return field.options === '' ? [] : field.options.split('\n');
}

function propertyType(kind: FormFieldKind): string {
  if (kind === 'list') return 'array';
  if (kind === 'checkbox') return 'boolean';
  if (kind === 'number' || kind === 'integer') return kind;
  return 'string';
}

function propertyDefault(field: FormFieldDraft): string | number | boolean | string[] | undefined {
  if (field.kind === 'list') return [...field.listDefault];
  if (field.kind === 'checkbox') return field.defaultValue === 'true';
  if (field.kind === 'integer' || field.kind === 'number')
    return parseFormNumber(field.defaultValue, field.kind) ?? undefined;
  return field.defaultValue;
}

function applySecretSchema(result: JsonObject, field: FormFieldDraft): void {
  // writeOnly can protect an email/date without replacing its validation format.
  if (fieldKind(field.base) !== 'secret') {
    result.format = 'password';
    result.writeOnly = true;
  }
  delete result.enum;
  delete result['x-urm-enum-labels'];
  delete result.items;
}

function applyChoiceSchema(result: JsonObject, field: FormFieldDraft): void {
  const choices: JsonObject = field.kind === 'list' ? { type: 'string' } : result;
  const options = fieldOptions(field);
  delete choices['x-urm-enum-labels'];
  if (field.kind === 'select' || options.length) choices.enum = options;
  if (field.optionLabels !== '') choices['x-urm-enum-labels'] = field.optionLabels.split('\n');
  if (field.kind !== 'list') return;
  result.items = choices;
  result.uniqueItems = true;
  delete result.minItems;
  delete result.maxItems;
  if (field.minItems !== '') result.minItems = Number(field.minItems);
  if (field.maxItems !== '') result.maxItems = Number(field.maxItems);
}

function propertySchema(field: FormFieldDraft): JsonObject {
  const result: JsonObject = { ...field.base, title: field.title.trim() };
  delete result.default;
  delete result.description;
  delete result['x-urm-visible-if'];
  if (field.visibleIf !== undefined) result['x-urm-visible-if'] = field.visibleIf;
  if (field.description.trim()) result.description = field.description.trim();
  result.type = propertyType(field.kind);
  if (field.kind === 'secret') applySecretSchema(result, field);
  else if (field.kind === 'email' || field.kind === 'date') result.format = field.kind;
  else if (field.kind === 'select' || field.kind === 'list') applyChoiceSchema(result, field);
  if (field.hasDefault && field.kind !== 'secret') {
    const value = propertyDefault(field);
    if (value !== undefined) result.default = value;
  }
  return result;
}

export function formSchemaFromDraft(draft: FormDraft): JsonObject {
  return {
    type: 'object',
    title: draft.title.trim(),
    ...(draft.description.trim() ? { description: draft.description.trim() } : {}),
    properties: Object.fromEntries(
      draft.fields.map((field) => [field.name.trim(), propertySchema(field)]),
    ),
    required: draft.fields.filter((field) => field.required).map((field) => field.name.trim()),
    additionalProperties: false,
    'x-urm-order': draft.fields.map((field) => field.name.trim()),
  };
}

export type FormDraftProblem =
  | 'title'
  | 'field-name'
  | 'field-title'
  | 'duplicate'
  | 'options'
  | 'default'
  | 'limit'
  | 'description'
  | 'visibility';
// Visibility is validated over the complete graph, not an isolated property.
// Array constraints share one localized validation message.

export const FORM_DRAFT_PROBLEM_MESSAGES: Record<FormDraftProblem, MessageKey> = {
  title: 'formProblemTitle',
  'field-name': 'formProblemFieldName',
  'field-title': 'formProblemFieldTitle',
  duplicate: 'formProblemDuplicate',
  options: 'formProblemOptions',
  default: 'formProblemDefault',
  limit: 'formProblemLimit',
  description: 'formProblemDescription',
  visibility: 'formProblemVisibility',
};

export function formDraftProblem(draft: FormDraft): FormDraftProblem | null {
  if (!draft.title.trim() || draft.title.trim().length > 160) return 'title';
  if (draft.description.length > 1000) return 'description';
  if (draft.fields.length > FORM_FIELD_LIMIT) return 'limit';
  const names = new Set<string>();
  for (const field of draft.fields) {
    const name = field.name.trim();
    if (!FIELD_NAME_PATTERN.test(name) || name.length > 80) return 'field-name';
    if (names.has(name)) return 'duplicate';
    names.add(name);
    const problem = fieldProblem(field);
    if (problem) return problem;
  }
  return formState(formSchemaFromDraft(draft), {}).valid ? null : 'visibility';
}

export function draftComparisonFields(draft: FormDraft): ComparisonField[] {
  return draft.fields.map((field) => ({
    name: field.name.trim(),
    secret: field.kind === 'secret',
    schema: propertySchema(field),
  }));
}

/** Exclude self, secrets and every controller whose dependency chain reaches the target. */
export function visibilityControllers(draft: FormDraft, target: FormFieldDraft): ComparisonField[] {
  return draftComparisonFields(draft).filter((candidate) => {
    // Reserved dunder names are never offered as visibility controllers: the
    // API rejects them, so a picker that offered one would author a refused form.
    if (!candidate.name || candidate.name.startsWith('__') || !whenOperators(candidate).length)
      return false;
    const visited = new Set<string>();
    let name: string | undefined = candidate.name;
    while (name !== undefined) {
      if (name === target.name.trim() || visited.has(name)) return false;
      visited.add(name);
      const condition = schemaObject(
        draft.fields.find((field) => field.name.trim() === name)?.visibleIf,
      );
      name = typeof condition?.field === 'string' ? condition.field : undefined;
    }
    return true;
  });
}

/** Only valid, unique renames change references; invalid intermediate names retain diagnostics. */
export function updateFormField(
  draft: FormDraft,
  previous: FormFieldDraft,
  next: FormFieldDraft,
): FormDraft {
  const from = previous.referenceName || previous.name.trim();
  const to = next.name.trim();
  const rename =
    from !== to &&
    FIELD_NAME_PATTERN.test(to) &&
    to.length <= 80 &&
    !draft.fields.some((field) => field.uiKey !== previous.uiKey && field.name.trim() === to);
  return {
    ...draft,
    fields: draft.fields.map((field) => {
      const updated =
        field.uiKey === previous.uiKey
          ? { ...next, referenceName: rename ? to : previous.referenceName }
          : field;
      const condition = schemaObject(updated.visibleIf);
      return rename && condition?.field === from
        ? { ...updated, visibleIf: { ...condition, field: to } }
        : updated;
    }),
  };
}

function choiceProblem(field: FormFieldDraft, options: string[]): FormDraftProblem | null {
  if (
    (field.kind === 'select' || field.kind === 'list') &&
    (options.length > 100 ||
      new Set(options).size !== options.length ||
      options.some((option) => !safeFormLiteral(option)))
  )
    return 'options';
  if (field.optionLabels !== '') {
    const labels = field.optionLabels.split('\n');
    if (
      labels.length !== options.length ||
      labels.some(
        (label) =>
          !label.trim() ||
          !safeFormLiteral(label) ||
          Array.from(label).length > 160 ||
          /\p{Cc}/u.test(label),
      )
    )
      return 'options';
  }
  if (field.kind === 'select' && !options.length) return 'options';
  return null;
}

function listProblem(field: FormFieldDraft, options: string[]): FormDraftProblem | null {
  if (field.kind !== 'list') return null;
  const items = schemaObject(field.base.items);
  if (
    field.base.writeOnly === true ||
    field.base.format === 'password' ||
    items?.writeOnly === true ||
    items?.format === 'password' ||
    items?.format === 'urm-secret-ref'
  )
    return 'options';
  const min = field.minItems === '' ? 0 : Number(field.minItems);
  const max = field.maxItems === '' ? 100 : Number(field.maxItems);
  if (!Number.isInteger(min) || !Number.isInteger(max) || min < 0 || max > 100 || min > max)
    return 'default';
  if (
    field.hasDefault &&
    (!safeFormLiteral(field.listDefault) ||
      field.listDefault.length < min ||
      field.listDefault.length > max ||
      (options.length > 0 && field.listDefault.some((value) => !options.includes(value))))
  )
    return 'default';
  return null;
}

function defaultProblem(field: FormFieldDraft, options: string[]): FormDraftProblem | null {
  if (field.hasDefault && field.kind !== 'secret') {
    if (!safeFormLiteral(propertyDefault(field))) return 'default';
    if (
      (field.kind === 'number' || field.kind === 'integer') &&
      parseFormNumber(field.defaultValue, field.kind) === null
    )
      return 'default';
    if (field.kind === 'select' && !options.includes(field.defaultValue)) return 'default';
  }
  return null;
}

function fieldProblem(field: FormFieldDraft): FormDraftProblem | null {
  if (!field.title.trim() || field.title.trim().length > 160) return 'field-title';
  if (field.description.length > 1000) return 'description';
  const options = fieldOptions(field);
  return (
    choiceProblem(field, options) ?? listProblem(field, options) ?? defaultProblem(field, options)
  );
}

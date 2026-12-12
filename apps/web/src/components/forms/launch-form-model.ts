import type { RunVariables, ProcessBody, ActionDefinition } from '@/api';
import type { Language } from '@/i18n/context';
import { nodeDisplayLabel } from '@/components/urm/canvas/model/node-label';
import {
  fieldValue,
  formState,
  requiredFieldNames,
  schemaObject,
  normalizedSchema,
  registryField,
  safeFormLiteral,
  supportsSchema,
  type JsonObject,
} from './schema-model';
import { formSchemaFromDraft, type FormFieldDraft } from './form-editor-model';

export interface GraphLiteral {
  id: string;
  label: string;
  value: string | number | boolean | string[];
}

function matchesLiteralType(input: JsonObject, value: GraphLiteral['value']): boolean {
  return (
    input.type === typeof value ||
    (input.type === 'integer' && typeof value === 'number' && Number.isSafeInteger(value))
  );
}

function publicManifestLiteral(
  input: JsonObject | null,
  root: JsonObject | null,
  value: GraphLiteral['value'],
): boolean {
  if (!input || !root) return false;
  const items = schemaObject(input.items);
  if (input.writeOnly === true || input.format === 'password' || input.format === 'urm-secret-ref')
    return false;
  if (input.type !== 'array') return matchesLiteralType(input, value);
  if (items?.writeOnly === true || items?.format === 'password') return false;
  return Array.isArray(value) && supportsSchema(input, root);
}

/** Action literals need a known, non-secret manifest input; set values are literal-only. */
export function graphLiterals(
  body: ProcessBody | undefined,
  catalog: readonly ActionDefinition[] = [],
  language: Language = 'ru',
): GraphLiteral[] {
  return (body?.nodes ?? []).flatMap((node) => {
    if (node.type !== 'action' && node.type !== 'set') return [];
    const manifest = catalog.find((action) => action.name === node.action)?.inputs_schema;
    const root = schemaObject(manifest);
    const properties = schemaObject(root?.properties);
    return Object.entries(
      node.type === 'action' ? (node.inputs ?? {}) : (node.values ?? {}),
    ).flatMap(([name, value]) => {
      if (!safeFormLiteral(value)) return [];
      if (node.type === 'action') {
        const raw = schemaObject(fieldValue(properties, name));
        const input = raw && root ? normalizedSchema(raw, root) : null;
        if (!publicManifestLiteral(input, root, value)) return [];
      }
      return [
        {
          id: `${node.id}.${name}`,
          label: `${nodeDisplayLabel(node, language, catalog)} · ${name}`,
          value,
        },
      ];
    });
  });
}

function copyChoices(field: FormFieldDraft, value: GraphLiteral['value']): FormFieldDraft | null {
  if (field.kind !== 'select' && field.kind !== 'list') return null;
  let options: string[];
  if (typeof value === 'string') options = [value];
  else if (Array.isArray(value)) options = value;
  else return null;
  const choices =
    field.kind === 'list' ? { items: { type: 'string', enum: options } } : { enum: options };
  return {
    ...field,
    options: options.join('\n'),
    optionLabels: '',
    base: { ...field.base, ...choices },
  };
}

function validListDefault(
  field: FormFieldDraft,
  value: GraphLiteral['value'],
  choices: unknown,
): value is string[] {
  if (!Array.isArray(value)) return false;
  return (
    value.length >= Number(field.minItems || 0) &&
    value.length <= Number(field.maxItems || 100) &&
    (!Array.isArray(choices) || value.every((item) => choices.includes(item)))
  );
}

// Split at the sole @ and last dot instead of backtracking across arbitrary dot runs.
function validEmail(value: string): boolean {
  if (/\s/u.test(value)) return false;
  const at = value.indexOf('@');
  const dot = value.lastIndexOf('.');
  return at > 0 && at === value.lastIndexOf('@') && dot > at + 1 && dot < value.length - 1;
}

function validStringDefault(property: JsonObject, value: string): boolean {
  const length = Array.from(value).length;
  if (typeof property.minLength === 'number' && length < property.minLength) return false;
  if (typeof property.maxLength === 'number' && length > property.maxLength) return false;
  if (property.format === 'email') return validEmail(value);
  if (property.format !== 'date') return true;
  const date = new Date(`${value}T00:00:00Z`);
  return (
    /^\d{4}-\d{2}-\d{2}$/.test(value) &&
    Number.isFinite(date.getTime()) &&
    date.toISOString().slice(0, 10) === value
  );
}

function validScalarDefault(property: JsonObject, value: GraphLiteral['value']): boolean {
  if (!matchesLiteralType(property, value)) return false;
  if (Array.isArray(property.enum) && !property.enum.includes(value)) return false;
  if (typeof value === 'string') return validStringDefault(property, value);
  if (typeof value !== 'number') return true;
  return (
    !(typeof property.minimum === 'number' && value < property.minimum) &&
    !(typeof property.maximum === 'number' && value > property.maximum)
  );
}

export function copyGraphLiteral(
  field: FormFieldDraft,
  literal: GraphLiteral,
  destination: 'default' | 'choices',
): FormFieldDraft | null {
  const value = literal.value;
  if (field.kind === 'secret' || !safeFormLiteral(value)) return null;
  if (destination === 'choices') return copyChoices(field, value);
  const schema = formSchemaFromDraft({ title: 'Copy', description: '', fields: [field] });
  const property = schemaObject(fieldValue(schema.properties, field.name.trim()));
  if (!property) return null;
  const choices = field.kind === 'list' ? schemaObject(property.items)?.enum : property.enum;
  if (field.kind === 'list') {
    if (!validListDefault(field, value, choices)) return null;
    return { ...field, hasDefault: true, listDefault: [...value] };
  }
  if (!validScalarDefault(property, value)) return null;
  return { ...field, hasDefault: true, defaultValue: String(value) };
}

export function launchFormFields(schema: unknown): { name: string; secret: boolean }[] {
  const properties = schemaObject(schemaObject(schema)?.properties) ?? {};
  return Object.entries(properties).map(([name, child]) => {
    const field = schemaObject(child);
    return { name, secret: field?.writeOnly === true || field?.format === 'password' };
  });
}

export function missingFormFields(schema: unknown, values: JsonObject): string[] {
  const state = formState(schema, values);
  const required = requiredFieldNames(schema, state.values);
  return [...required].filter((name) => {
    const properties = schemaObject(schemaObject(schema)?.properties) ?? {};
    if (Object.hasOwn(properties, name) && !state.visible.has(name)) return false;
    const value = fieldValue(state.values, name);
    return value === undefined || value === null;
  });
}

export function formFieldTitle(schema: unknown, name: string): string {
  const properties = schemaObject(schemaObject(schema)?.properties);
  const field = schemaObject(fieldValue(properties, name));
  return typeof field?.title === 'string' ? field.title : name;
}

const CANONICAL_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const COMPACT_UUID = /^[0-9a-f]{32}$/i;

/** Registry ids accept canonical, compact, braced and `urn:uuid:` forms. */
function isRegistryUuid(value: string): boolean {
  if (/^urn:uuid:/i.test(value)) return CANONICAL_UUID.test(value.slice(9));
  if (value.startsWith('{') && value.endsWith('}')) {
    return CANONICAL_UUID.test(value.slice(1, -1));
  }
  return CANONICAL_UUID.test(value) || COMPACT_UUID.test(value);
}

function validRegistryAnswer(
  value: unknown,
  shape: 'scalar' | 'list' | undefined,
  uuid: (candidate: string) => boolean,
): boolean {
  if (shape === 'scalar') return typeof value === 'string' && uuid(value);
  if (shape === 'list')
    return Array.isArray(value) && value.every((item) => typeof item === 'string' && uuid(item));
  return true;
}

/** Reject unsupported values instead of coercing booleans or numbers into strings. */
export function launchFormAnswers(values: JsonObject, schema: unknown): RunVariables | null {
  const state = formState(schema, values);
  if (!state.valid) return null;
  const entries: [string, string | number | boolean | string[]][] = [];
  const properties = schemaObject(schemaObject(schema)?.properties) ?? {};
  for (const [name, value] of Object.entries(state.values)) {
    if (value === undefined) continue;
    const personKind = registryField(properties[name]);
    if (!validRegistryAnswer(value, personKind?.shape, isRegistryUuid)) return null;
    if (typeof value === 'string' || typeof value === 'boolean') entries.push([name, value]);
    else if (typeof value === 'number' && Number.isFinite(value)) entries.push([name, value]);
    else if (
      Array.isArray(value) &&
      value.length <= 100 &&
      new Set(value).size === value.length &&
      value.every((item): item is string => typeof item === 'string' && !/secret:\/\//i.test(item))
    )
      entries.push([name, [...value]]);
    else return null;
  }
  return Object.fromEntries(entries);
}

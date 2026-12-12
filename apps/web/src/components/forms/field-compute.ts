import { isObject, type JsonObject } from './schema-model';
import { translit } from '@/lib/translit';

function slug(value: string): string {
  return translit(value)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-|-$/g, '');
}

function applyFilter(value: string, filter: string): string | null {
  switch (filter.trim()) {
    case 'translit':
      return translit(value);
    case 'lower':
      return value.toLowerCase();
    case 'upper':
      return value.toUpperCase();
    case 'slug':
      return slug(value);
    case 'first':
      return value.slice(0, 1);
    default:
      return null;
  }
}

/**
 * Resolve one `x-urm-compute` template against current launch-form values.
 * Only sibling fields are readable; a missing value, a secret field or an
 * unknown filter leaves the computed default empty rather than guessing.
 */
export function computeFieldValue(
  template: string,
  values: JsonObject,
  secretFields: ReadonlySet<string> = new Set(),
): string | undefined {
  let result = '';
  let index = 0;
  while (index < template.length) {
    const open = template.indexOf('{{', index);
    if (open === -1) {
      result += template.slice(index);
      break;
    }
    result += template.slice(index, open);
    const close = template.indexOf('}}', open + 2);
    if (close === -1) return undefined;
    const expression = template.slice(open + 2, close).trim();
    const [name, ...filters] = expression.split('|').map((part) => part.trim());
    if (!name || secretFields.has(name)) return undefined;
    const raw = values[name];
    if (typeof raw !== 'string' || raw.trim() === '') return undefined;
    let value = raw;
    for (const filter of filters) {
      const next = applyFilter(value, filter);
      if (next === null) return undefined;
      value = next;
    }
    result += value;
    index = close + 2;
  }
  return result;
}

function updateComputedDefault(
  name: string,
  property: unknown,
  values: JsonObject,
  overrides: ReadonlySet<string>,
  secretFields: ReadonlySet<string>,
): boolean {
  if (!isObject(property) || typeof property['x-urm-compute'] !== 'string') return false;
  if (overrides.has(name)) return false;
  const computed = computeFieldValue(property['x-urm-compute'], values, secretFields);
  if (computed !== undefined) {
    if (values[name] === computed) return false;
    values[name] = computed;
    return true;
  }
  if (typeof values[name] !== 'string' || values[name] === '') return false;
  values[name] = '';
  return true;
}

/** Fill computed defaults that the author declared and the user has not overridden. */
export function applyComputedDefaults(
  schema: JsonObject,
  values: JsonObject,
  overrides: ReadonlySet<string>,
): JsonObject {
  const properties = isObject(schema.properties) ? schema.properties : {};
  const secretFields = new Set(
    Object.entries(properties)
      .filter(
        ([, property]) =>
          isObject(property) && (property.writeOnly === true || property.format === 'password'),
      )
      .map(([name]) => name),
  );
  const next: JsonObject = { ...values };
  let changed = true;
  let iterations = 0;
  while (changed && iterations < 5) {
    changed = false;
    iterations += 1;
    for (const [name, property] of Object.entries(properties)) {
      if (updateComputedDefault(name, property, next, overrides, secretFields)) changed = true;
    }
  }
  return next;
}

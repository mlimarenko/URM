import { formComparison, comparisonMatches, type WhenComparison } from './form-comparison';
import { isResourceRef, sameRef } from '@/lib/resource-identity';

export type JsonObject = Record<string, unknown>;

/** Local operation-form projection, not a published process form annotation. */
export const resourceReferenceSchema = {
  type: 'object',
  format: 'urm-resource-ref',
  additionalProperties: false,
  properties: {
    source_id: { type: 'string' },
    resource_type: { type: 'string' },
    external_id: { type: 'string' },
  },
  required: ['source_id', 'resource_type', 'external_id'],
};

export function resourceReferenceField(value: unknown): 'scalar' | 'list' | null {
  const field = schemaObject(value);
  const item = field?.type === 'array' ? schemaObject(field.items) : field;
  if (
    item?.type !== 'object' ||
    item.format !== 'urm-resource-ref' ||
    item.additionalProperties !== false ||
    item.writeOnly === true ||
    field?.writeOnly === true ||
    field?.format === 'password' ||
    field?.format === 'urm-secret-ref'
  )
    return null;
  const keys = resourceReferenceSchema.required;
  const properties = schemaObject(item.properties);
  if (
    !properties ||
    Object.keys(properties).length !== keys.length ||
    !Array.isArray(item.required) ||
    item.required.length !== keys.length ||
    !keys.every(
      (key) =>
        Array.isArray(item.required) &&
        item.required.includes(key) &&
        schemaObject(properties[key])?.type === 'string' &&
        Object.keys(schemaObject(properties[key]) ?? {}).every((name) => name === 'type'),
    )
  )
    return null;
  return field?.type === 'array' ? 'list' : 'scalar';
}

function decimalIdentity(value: string): string | null {
  const match = /^(-?)(0|[1-9]\d*)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/.exec(value);
  if (!match) return null;
  const fraction = match[3] ?? '';
  let digits = `${match[2] ?? ''}${fraction}`.replace(/^0+/, '');
  if (digits === '') return '0';
  let exponent = Number(match[4] ?? '0') - fraction.length;
  while (digits.endsWith('0')) {
    digits = digits.slice(0, -1);
    exponent += 1;
  }
  return Number.isSafeInteger(exponent) ? `${match[1] ?? ''}${digits}e${String(exponent)}` : null;
}

/** JSON decimal/scientific syntax; no decimal-value loss on Number/string round-trip.
 * Integer schemas additionally require a safe mathematical integer (including 1.0/1e3).
 */
export function parseFormNumber(raw: string, type: 'number' | 'integer'): number | null {
  const number = Number(raw);
  if (!Number.isFinite(number) || (type === 'integer' && !Number.isSafeInteger(number)))
    return null;
  const identity = decimalIdentity(raw);
  return identity !== null && identity === decimalIdentity(String(number)) ? number : null;
}

export function isObject(value: unknown): value is JsonObject {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

export function schemaObject(value: unknown): JsonObject | null {
  return isObject(value) ? value : null;
}

export type RegistryKind = 'person' | 'account' | 'group';
/** Registry metadata is scalar format or list item format, never array format. */
export function registryField(
  value: unknown,
): { kind: RegistryKind; shape: 'scalar' | 'list' } | null {
  const field = schemaObject(value);
  const items =
    field?.type === 'array' && field.format === undefined ? schemaObject(field.items) : null;
  let shape: 'scalar' | 'list' | null = null;
  if (field?.type === 'string') shape = 'scalar';
  else if (items?.type === 'string') shape = 'list';
  const format = shape === 'scalar' ? field?.format : items?.format;
  if (!shape) return null;
  if (format === 'urm-person-id') return { kind: 'person', shape };
  if (format === 'urm-account-id') return { kind: 'account', shape };
  if (format === 'urm-group-id') return { kind: 'group', shape };
  return null;
}

function propertyType(prop: unknown): string | undefined {
  const obj = schemaObject(prop);
  if (!obj) return undefined;
  if (typeof obj.type === 'string') return obj.type;
  if (Array.isArray(obj.anyOf)) {
    const nonNull: unknown = obj.anyOf.find((item) => schemaObject(item)?.type !== 'null');
    const innerType = schemaObject(nonNull)?.type;
    if (typeof innerType === 'string') return innerType;
  }
  return undefined;
}

const PRIORITY_KEY_ORDER = [
  'dialect',
  'mode',
  'hosts',
  'port',
  'base_url',
  'from_address',
  'base_dn',
  'user_parent_dn',
  'bind_dn',
  'admin_username',
  'username',
  'bind_password_ref',
  'admin_password_ref',
  'password_ref',
  'timeout_seconds',
  'user_filter',
  'ca_certificate_pem',
];

function isConnectionConfigSchema(keys: readonly string[], properties: JsonObject): boolean {
  return keys.some((key) => {
    const prop = schemaObject(properties[key]);
    return (
      prop?.format === 'urm-secret-ref' ||
      key === 'dialect' ||
      key === 'base_dn' ||
      key === 'bind_dn' ||
      key === 'base_url' ||
      key === 'hosts'
    );
  });
}

function propertyPriority(key: string, prop: unknown, requiredSet: ReadonlySet<string>): number {
  const type = propertyType(prop);
  if (type === 'boolean') return 300;
  if (type === 'object') return 250;
  const knownIndex = PRIORITY_KEY_ORDER.indexOf(key);
  if (knownIndex !== -1) return knownIndex;
  const isRequired = requiredSet.has(key);
  if (type === 'array') return isRequired ? 90 : 190;
  return isRequired ? 50 : 150;
}

/** Presentation order must name every property exactly once. */
export function orderedProperties(schema: JsonObject): [string, unknown][] {
  const properties = schemaObject(schema.properties) ?? {};
  const keys = Object.keys(properties);
  const order = schema['x-urm-order'];
  if (
    Array.isArray(order) &&
    order.length === keys.length &&
    new Set(order).size === keys.length &&
    order.every((key) => typeof key === 'string' && Object.hasOwn(properties, key))
  )
    return order.map((key: string) => [key, properties[key]]);
  if (!isConnectionConfigSchema(keys, properties)) {
    return Object.entries(properties);
  }
  const requiredSet = new Set(
    Array.isArray(schema.required)
      ? schema.required.filter((item): item is string => typeof item === 'string')
      : [],
  );
  return Object.entries(properties)
    .map((entry, index) => ({
      entry,
      index,
      rank: propertyPriority(entry[0], entry[1], requiredSet),
    }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map((item) => item.entry);
}

export function enumLabels(schema: JsonObject): string[] | undefined {
  const labels = schema['x-urm-enum-labels'];
  return Array.isArray(labels) &&
    Array.isArray(schema.enum) &&
    labels.length === schema.enum.length &&
    labels.every((label): label is string => typeof label === 'string')
    ? labels
    : undefined;
}

export function safeFormLiteral(value: unknown): value is string | number | boolean | string[] {
  if (typeof value === 'string') return !/secret:\/\/|\$\{|\{\{|\{%|fieldsecret\s*\(/i.test(value);
  if (typeof value === 'number') return Number.isFinite(value);
  if (typeof value === 'boolean') return true;
  return (
    Array.isArray(value) &&
    value.length <= 100 &&
    new Set(value).size === value.length &&
    value.every((item) => typeof item === 'string' && safeFormLiteral(item))
  );
}

/** JSON data never supplies inherited members such as `constructor`. */
export function fieldValue(value: unknown, name: string): unknown {
  return isObject(value) && Object.hasOwn(value, name) ? value[name] : undefined;
}

function withoutKeys(schema: JsonObject, keys: readonly string[]): JsonObject {
  return Object.fromEntries(Object.entries(schema).filter(([key]) => !keys.includes(key)));
}

// A resolved schema node together with the set of local `$defs` pointers
// already expanded to reach it. Every consumer that walks down an object's
// `properties` (`withDefaults`, `SchemaForm`'s
// support check) threads this same `ancestry` into its own recursive calls,
// so a `$ref` that loops back to an ancestor is caught exactly once instead
// of re-expanding forever.
interface SchemaNode {
  readonly schema: JsonObject;
  readonly ancestry: ReadonlySet<string>;
}

// Backstop on top of cycle detection: a non-cyclic but very long `$ref`
// alias chain still terminates instead of relying solely on stack depth.
const MAX_REF_DEPTH = 32;

function resolveRef(
  schema: JsonObject,
  root: JsonObject,
  ancestry: ReadonlySet<string>,
  binding = false,
): SchemaNode | null {
  if (binding && !bindingAnnotationsSupported(schema)) return null;
  const reference = schema.$ref;
  if (typeof reference !== 'string') return { schema, ancestry };
  // Only a local `#/$defs/...` ref is supported; external documents and
  // `$anchor`/JSON-Pointer-into-siblings forms fail closed by design.
  if (!reference.startsWith('#/$defs/')) return null;
  if (ancestry.has(reference) || ancestry.size >= (binding ? 7 : MAX_REF_DEPTH)) return null;
  const target = schemaObject(fieldValue(root.$defs, reference.slice('#/$defs/'.length)));
  if (!target) return null;
  const resolvedTarget = resolveRef(target, root, new Set(ancestry).add(reference), binding);
  if (!resolvedTarget) return null;
  if (binding) {
    if (schema.type !== undefined && schema.type !== resolvedTarget.schema.type) return null;
    return {
      ...resolvedTarget,
      schema: {
        ...resolvedTarget.schema,
        ...(secretAnnotation(schema) ? { writeOnly: true } : {}),
      },
    };
  }
  // Draft 2020-12: keywords beside `$ref` apply on top of the referenced
  // schema rather than being ignored; Pydantic relies on this to attach a
  // field-specific `title` to a shared `$defs` entry.
  const siblings = withoutKeys(schema, ['$ref']);
  return { schema: { ...resolvedTarget.schema, ...siblings }, ancestry: resolvedTarget.ancestry };
}

// Draft 2020-12 nullability as this form renders it: the annotation survives
// `normalizedSchema`, so an input that accepts `null` can offer an explicit
// "not set" choice instead of silently substituting a concrete default.
const NULLABLE_ANNOTATION = 'x-urm-nullable';

/** Effective-schema proof that the field accepts `null` as a real value. */
export function isNullableField(effective: JsonObject): boolean {
  return effective[NULLABLE_ANNOTATION] === true;
}

function resolveNullable(
  schema: JsonObject,
  root: JsonObject,
  ancestry: ReadonlySet<string>,
): SchemaNode | null {
  if (!Array.isArray(schema.anyOf)) return { schema, ancestry };
  // Only the exact `X | None` shape Pydantic emits is supported: anything
  // else (no null branch, more than one non-null branch) is a composition
  // this form cannot render and fails closed rather than guessing a branch.
  const nonNull = schema.anyOf.filter((variant) => schemaObject(variant)?.type !== 'null');
  if (nonNull.length !== 1) return null;
  const inner = schemaObject(nonNull[0]);
  if (!inner) return null;
  const resolvedInner = resolveNode(inner, root, ancestry);
  if (!resolvedInner) return null;
  // The wrapper itself carries `default`/`title`/`description` for the
  // field (Pydantic never puts `default` on the unwrapped variant), so it
  // applies on top of the unwrapped schema; `anyOf` itself is consumed.
  // The nullable annotation is kept so a control can offer "not set"
  // separately from the inner value instead of collapsing both to a default.
  const wrapperSiblings = withoutKeys(schema, ['anyOf']);
  return {
    schema: { ...resolvedInner.schema, ...wrapperSiblings, [NULLABLE_ANNOTATION]: true },
    ancestry: resolvedInner.ancestry,
  };
}

function resolveNode(
  schema: JsonObject,
  root: JsonObject,
  ancestry: ReadonlySet<string>,
): SchemaNode | null {
  const ref = resolveRef(schema, root, ancestry);
  if (!ref) return null;
  // `oneOf`/`allOf` composition is not implemented by this form; only the
  // nullable `anyOf` shape handled below is. Reject rather than rendering a
  // field that ignores the composition's actual constraints.
  if (ref.schema.oneOf !== undefined || ref.schema.allOf !== undefined) return null;
  return resolveNullable(ref.schema, root, ref.ancestry);
}

// Canonical bounded, cycle-safe schema traversal. Every place in this module
// and in schema-form.tsx that needs "the effective schema at this node" or
// "the effective schema of a child while walking down properties" goes
// through this one function; there is no second ref/nullable resolver to
// drift out of sync with it.
function resolveSchemaNode(
  schema: JsonObject,
  root: JsonObject,
  ancestry: ReadonlySet<string> = new Set(),
): SchemaNode | null {
  return resolveNode(schema, root, ancestry);
}

export function normalizedSchema(schema: JsonObject, root: JsonObject): JsonObject | null {
  return resolveSchemaNode(schema, root)?.schema ?? null;
}

const unsupportedBindingKeys = [
  'allOf',
  'patternProperties',
  'unevaluatedProperties',
  'dependentSchemas',
  'dependencies',
  '$dynamicRef',
  '$recursiveRef',
  'additionalItems',
  'if',
  'then',
  'else',
  'not',
  'prefixItems',
  'contains',
  'unevaluatedItems',
];

function secretAnnotation(schema: JsonObject): boolean {
  return (
    schema.writeOnly === true || schema.format === 'password' || schema.format === 'urm-secret-ref'
  );
}

function bindingAnnotationsSupported(schema: JsonObject): boolean {
  if (unsupportedBindingKeys.some((key) => Object.hasOwn(schema, key))) return false;
  if (schema.writeOnly !== undefined && typeof schema.writeOnly !== 'boolean') return false;
  if (schema.type !== undefined && typeof schema.type !== 'string') return false;
  if (schema.anyOf !== undefined && schema.oneOf !== undefined) return false;
  return (
    schema.$ref === undefined ||
    ![
      'const',
      'enum',
      'required',
      'discriminator',
      'anyOf',
      'oneOf',
      'properties',
      'items',
      'additionalProperties',
    ].some((key) => Object.hasOwn(schema, key))
  );
}

export interface BindingType {
  kinds: readonly string[];
  items: readonly string[];
  secret: boolean;
}

function scalarBindingUnion(
  schema: JsonObject,
  root: JsonObject,
  union: unknown,
  depth: number,
): BindingType | null {
  if (!Array.isArray(union) || union.length === 0) return null;
  const branches = union.map((branch) => schemaBindingType(branch, root, depth));
  const scalarKinds = new Set(['string', 'number', 'integer', 'boolean', 'null']);
  if (
    branches.some(
      (branch) =>
        !branch || branch.items.length > 0 || branch.kinds.some((kind) => !scalarKinds.has(kind)),
    )
  )
    return null;
  const kinds = [...new Set(branches.flatMap((branch) => branch?.kinds ?? []))];
  if (schema.type !== undefined && kinds.some((kind) => kind !== schema.type)) return null;
  return {
    kinds,
    items: [],
    secret: secretAnnotation(schema) || branches.some((branch) => branch?.secret),
  };
}

/** Raw schema proof, not renderer normalization: nullable branches stay present.
 * The reference walk is shared with the literal renderer, with the runtime's
 * stricter eight-node budget and redacted-wrapper policy for binding proofs.
 */
export function schemaBindingType(
  schema: unknown,
  root: unknown = schema,
  depth = 0,
): BindingType | null {
  const raw = schemaObject(schema);
  const base = schemaObject(root);
  if (!raw || !base || depth >= 8) return null;
  const node = resolveRef(raw, base, new Set(), true);
  if (!node || depth + node.ancestry.size >= 8) return null;
  const effective = node.schema;
  const nextDepth = depth + node.ancestry.size + 1;
  const union = effective.anyOf ?? effective.oneOf;
  if (union !== undefined) return scalarBindingUnion(effective, base, union, nextDepth);
  const kind = effective.type;
  if (typeof kind !== 'string') return null;
  if (kind === 'array') {
    const item = schemaBindingType(effective.items, base, nextDepth);
    if (!item || item.secret || item.kinds.length !== 1 || item.kinds[0] !== 'string') return null;
    return { kinds: ['array'], items: ['string'], secret: secretAnnotation(effective) };
  }
  if (!['string', 'number', 'integer', 'boolean', 'null'].includes(kind)) return null;
  return { kinds: [kind], items: [], secret: secretAnnotation(effective) };
}

/** Required, non-null containers are the only traversable output objects. */
export function bindingObjectSchema(schema: unknown, root: unknown): JsonObject | null {
  const raw = schemaObject(schema);
  const base = schemaObject(root);
  const node = raw && base ? resolveRef(raw, base, new Set(), true) : null;
  return node?.schema.type === 'object' &&
    !secretAnnotation(node.schema) &&
    node.schema.anyOf === undefined &&
    node.schema.oneOf === undefined
    ? node.schema
    : null;
}

export function withDefaults(schema: unknown, value: unknown): JsonObject {
  const root = schemaObject(schema);
  if (!root) return isObject(value) ? value : {};
  const schemaRoot: JsonObject = root;

  function materialize(
    rawSchema: JsonObject,
    current: unknown,
    ancestry: ReadonlySet<string>,
  ): unknown {
    const node = resolveSchemaNode(rawSchema, schemaRoot, ancestry);
    if (!node) return current;
    const { schema: effective, ancestry: nextAncestry } = node;
    if (current === undefined && Object.hasOwn(effective, 'default')) return effective.default;
    // An explicit `null` (as opposed to an absent/`undefined` field) is the
    // caller's data on a nullable object and must never be expanded into an
    // object populated from child defaults.
    if (current === null) return null;
    if (effective.type !== 'object') return current;
    const currentObject = isObject(current) ? current : undefined;
    const next = new Map(Object.entries(currentObject ?? {}));
    let hasValue = currentObject !== undefined;
    for (const [name, child] of Object.entries(schemaObject(effective.properties) ?? {})) {
      const childSchema = schemaObject(child);
      const childValue = childSchema
        ? materialize(childSchema, fieldValue(currentObject, name), nextAncestry)
        : undefined;
      if (childValue !== undefined) {
        next.set(name, childValue);
        hasValue = true;
      }
    }
    return hasValue ? Object.fromEntries(next) : undefined;
  }

  const result = materialize(schemaRoot, value, new Set());
  return isObject(result) ? result : {};
}

/** Raw form answers never inherit secret defaults, even from a malformed schema. */
export function initialFormValues(schema: unknown): JsonObject {
  if (hasFormVisibility(schema)) return formState(schema, {}).values;
  const root = schemaObject(schema);
  const properties = schemaObject(root?.properties) ?? {};
  const required = Array.isArray(root?.required) ? root.required : [];
  const values = withDefaults(schema, {});
  const entries = Object.entries(properties).flatMap<[string, unknown]>(([name, child]) => {
    const field = schemaObject(child);
    if (!field || field.writeOnly === true || field.format === 'password') return [];
    const value = fieldValue(values, name);
    if (value !== undefined && safeFormLiteral(value)) return [[name, value]];
    if (
      value === undefined &&
      field.type === 'array' &&
      required.includes(name) &&
      Number(field.minItems ?? 0) === 0 &&
      supportsSchema(field, root)
    )
      return [[name, []]];
    return field.type === 'boolean' ? [[name, false]] : [];
  });
  return Object.fromEntries(entries);
}

const supportedTypes = new Set(['object', 'string', 'integer', 'number', 'boolean', 'array']);

function hasFormVisibility(schema: unknown): boolean {
  return Object.values(schemaObject(schemaObject(schema)?.properties) ?? {}).some((child) =>
    Object.hasOwn(schemaObject(child) ?? {}, 'x-urm-visible-if'),
  );
}

export interface FormState {
  values: JsonObject;
  visible: ReadonlySet<string>;
  valid: boolean;
}

/** One dependency walk owns visibility, defaults and neutral UI initialization. */
export function formState(schema: unknown, answers: unknown): FormState {
  const root = schemaObject(schema);
  const properties = schemaObject(root?.properties) ?? {};
  const names = Object.keys(properties);
  if (!hasFormVisibility(schema))
    return {
      values: schemaObject(answers) ?? {},
      visible: new Set(names),
      valid: true,
    };
  const fields = names.map((name) => {
    const field = schemaObject(properties[name]);
    return { name, schema: field, secret: field !== null && secretAnnotation(field) };
  });
  const conditions = new Map<string, WhenComparison>();
  let valid = root?.type === 'object' && names.length <= 100;
  for (const field of fields) {
    if (!/^[A-Za-z_]\w*$/.test(field.name)) valid = false;
    if (
      !field.schema ||
      !['string', 'number', 'integer', 'boolean', 'array'].includes(String(field.schema.type))
    )
      valid = false;
    if (!Object.hasOwn(field.schema ?? {}, 'x-urm-visible-if')) continue;
    const condition = formComparison(field.schema?.['x-urm-visible-if'], fields);
    if (!condition || condition.field === field.name) valid = false;
    else conditions.set(field.name, condition);
  }
  const visible = new Set<string>();
  // Own-property-safe accumulator: a JSON field literally named `__proto__`
  // must survive as a value, not trigger the inherited prototype setter.
  const values: JsonObject = Object.create(null) as JsonObject;
  const visiting = new Set<string>();
  const visited = new Set<string>();
  const required = Array.isArray(root?.required) ? root.required : [];
  if (required.some((name) => typeof name !== 'string' || !Object.hasOwn(properties, name)))
    valid = false;
  function visit(name: string): void {
    if (visited.has(name)) return;
    if (visiting.has(name)) {
      valid = false;
      return;
    }
    visiting.add(name);
    const condition = conditions.get(name);
    if (condition) visit(condition.field);
    visiting.delete(name);
    visited.add(name);
    if (
      condition &&
      (!visible.has(condition.field) ||
        !comparisonMatches(condition, fieldValue(values, condition.field)))
    )
      return;
    visible.add(name);
    const field = schemaObject(properties[name]);
    if (!field) return;
    const supplied = fieldValue(answers, name);
    if (supplied !== undefined) {
      values[name] = supplied;
      return;
    }
    if (secretAnnotation(field)) return;
    if (Object.hasOwn(field, 'default') && safeFormLiteral(field.default)) {
      values[name] = field.default;
      return;
    }
    if (field.type === 'boolean') values[name] = false;
    else if (field.type === 'array' && required.includes(name) && Number(field.minItems ?? 0) === 0)
      values[name] = [];
  }
  names.forEach(visit);
  return valid ? { values, visible, valid } : { values: {}, visible: new Set(), valid: false };
}

/**
 * Static `required` narrowed by a matching `x-urm-required-if` predicate.
 * The annotation reuses the visibility comparison grammar against current
 * values; a field without one stays required, and a predicate that cannot be
 * read or names its own field keeps the field statically required.
 */
export function requiredFieldNames(schema: unknown, values: unknown): ReadonlySet<string> {
  const names = new Set<string>();
  const root = schemaObject(schema);
  if (!root || !Array.isArray(root.required)) return names;
  const properties = schemaObject(root.properties) ?? {};
  const data = schemaObject(values) ?? {};
  const fields = Object.entries(properties).map(([name, child]) => {
    const field = schemaObject(child);
    return { name, schema: field, secret: field !== null && secretAnnotation(field) };
  });
  for (const entry of root.required) {
    if (typeof entry !== 'string' || !Object.hasOwn(properties, entry)) continue;
    const field = schemaObject(properties[entry]);
    if (!Object.hasOwn(field ?? {}, 'x-urm-required-if')) {
      names.add(entry);
      continue;
    }
    const condition = formComparison(field?.['x-urm-required-if'], fields);
    if (!condition || condition.field === entry) {
      names.add(entry);
      continue;
    }
    if (comparisonMatches(condition, fieldValue(data, condition.field))) names.add(entry);
  }
  return names;
}

/** Reject schema constructs the form cannot render rather than silently omit fields. */
export function supportsSchema(schema: unknown, root: unknown = schema, depth = 0): boolean {
  const raw = schemaObject(schema);
  const base = schemaObject(root);
  if (!raw || !base || depth > 12) return false;
  if (hasFormVisibility(raw) && (depth !== 0 || !formState(raw, {}).valid)) return false;
  const resolved = normalizedSchema(raw, base);
  if (!resolved || typeof resolved.type !== 'string' || !supportedTypes.has(resolved.type))
    return false;
  if (
    resolved.format === 'urm-resource-ref' ||
    schemaObject(resolved.items)?.format === 'urm-resource-ref'
  )
    return resourceReferenceField(resolved) !== null;
  if (resolved.type === 'array') {
    const item = schemaObject(resolved.items);
    const effectiveItem = item && normalizedSchema(item, base);
    return (
      resolved.writeOnly !== true &&
      resolved.format !== 'password' &&
      effectiveItem?.type === 'string' &&
      effectiveItem.writeOnly !== true &&
      effectiveItem.format !== 'password' &&
      effectiveItem.format !== 'urm-secret-ref' &&
      (!Array.isArray(effectiveItem.enum) ||
        effectiveItem.enum.every((value) => typeof value === 'string' && safeFormLiteral(value)))
    );
  }
  if (resolved.type !== 'object')
    return !Array.isArray(resolved.enum) || resolved.enum.every((item) => typeof item === 'string');
  if (resolved.additionalProperties === true) return false;
  if (resolved['x-urm-order'] !== undefined) {
    const order = resolved['x-urm-order'];
    const keys = Object.keys(schemaObject(resolved.properties) ?? {});
    if (
      !Array.isArray(order) ||
      order.length !== keys.length ||
      new Set(order).size !== keys.length ||
      !order.every((key) => typeof key === 'string' && keys.includes(key))
    )
      return false;
  }
  return Object.values(schemaObject(resolved.properties) ?? {}).every((child) =>
    supportsSchema(child, base, depth + 1),
  );
}

function requiredObjectFieldsPresent(
  resolved: JsonObject,
  value: unknown,
  base: JsonObject,
): boolean {
  const state = hasFormVisibility(resolved) ? formState(resolved, value) : null;
  if (state && !state.valid) return false;
  const data = state?.values ?? (isObject(value) ? value : {});
  const required = Array.isArray(resolved.required)
    ? resolved.required.filter((key): key is string => typeof key === 'string')
    : [];
  const properties = schemaObject(resolved.properties) ?? {};
  const active = requiredFieldNames(resolved, data);
  return required.every((key) => {
    if (state?.visible.has(key) === false) return true;
    if (!Object.hasOwn(properties, key)) return false;
    // Fields whose predicates do not match stay optional.
    if (!active.has(key)) return true;
    return requiredFieldsPresent(fieldValue(properties, key), fieldValue(data, key), base);
  });
}

export function requiredFieldsPresent(
  schema: unknown,
  value: unknown,
  root: unknown = schema,
): boolean {
  const base = schemaObject(root);
  const raw = schemaObject(schema);
  const resolved = raw && base ? normalizedSchema(raw, base) : null;
  if (!resolved || !base) return false;
  const reference = resourceReferenceField(resolved);
  if (reference === 'scalar') return isResourceRef(value);
  if (reference === 'list')
    return (
      Array.isArray(value) &&
      value.every(isResourceRef) &&
      value.length >= Number(resolved.minItems ?? 0) &&
      value.length <= Number(resolved.maxItems ?? 128) &&
      value.every((ref, index) => !value.slice(0, index).some((other) => sameRef(ref, other)))
    );
  if (resolved.type === 'array' && resolved.uniqueItems === true) {
    return (
      Array.isArray(value) &&
      safeFormLiteral(value) &&
      value.length >= Number(resolved.minItems ?? 0) &&
      value.length <= Number(resolved.maxItems ?? 100)
    );
  }
  if (resolved.type !== 'object')
    return (
      value !== undefined &&
      value !== null &&
      value !== '' &&
      (!Array.isArray(value) || value.length > 0)
    );
  return requiredObjectFieldsPresent(resolved, value, base);
}

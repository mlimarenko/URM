import { parseFormNumber, safeFormLiteral, schemaObject, type JsonObject } from './schema-model';

export type WhenOperator = '==' | '!=' | '>' | '>=' | '<' | '<=' | 'in' | 'not in';
export interface WhenComparison {
  field: string;
  operator: WhenOperator;
  literal: string | number | boolean;
}
export interface ComparisonField {
  name: string;
  secret: boolean;
  schema?: JsonObject | null | undefined;
}

export function whenOperators(field: ComparisonField): WhenOperator[] {
  if (
    field.secret ||
    field.name.startsWith('__') ||
    field.schema?.writeOnly === true ||
    ['password', 'urm-secret-ref'].includes(String(field.schema?.format))
  )
    return [];
  if (field.schema?.type === 'array') {
    const item = schemaObject(field.schema.items);
    return item?.type === 'string' &&
      item.writeOnly !== true &&
      !['password', 'urm-secret-ref'].includes(String(item.format))
      ? ['in', 'not in']
      : [];
  }
  if (field.schema?.type === 'number' || field.schema?.type === 'integer')
    return ['==', '!=', '>', '>=', '<', '<='];
  return field.schema?.type === 'string' || field.schema?.type === 'boolean' ? ['==', '!='] : [];
}

function validLiteral(field: ComparisonField, value: unknown): value is WhenComparison['literal'] {
  if (!safeFormLiteral(value) || Array.isArray(value)) return false;
  if (typeof value === 'string' && value.includes('secret://')) return false;
  const schema = field.schema?.type === 'array' ? schemaObject(field.schema.items) : field.schema;
  if (Array.isArray(schema?.enum) && !schema.enum.includes(value)) return false;
  const type = field.schema?.type;
  if (type === 'string' || type === 'array') return typeof value === 'string';
  if (type === 'boolean') return typeof value === 'boolean';
  return (
    (type === 'number' || type === 'integer') &&
    typeof value === 'number' &&
    Number.isFinite(value) &&
    (type !== 'integer' || Number.isSafeInteger(value))
  );
}

function parsedLiteral(type: unknown, text: string): WhenComparison['literal'] | null {
  if (type === 'boolean') {
    if (text === 'True') return true;
    if (text === 'False') return false;
    return null;
  }
  if (type === 'number' || type === 'integer') return parseFormNumber(text, type);
  return text;
}

export function whenLiteral(
  field: ComparisonField,
  text: string,
): WhenComparison['literal'] | null {
  const value = parsedLiteral(field.schema?.type, text);
  return whenOperators(field).length && validLiteral(field, value) ? value : null;
}

export function whenLiteralText(value: WhenComparison['literal'] | undefined): string {
  if (typeof value === 'boolean') return value ? 'True' : 'False';
  return String(value ?? '');
}

export function initialWhenLiteral(field: ComparisonField): string {
  const schema = field.schema?.type === 'array' ? schemaObject(field.schema.items) : field.schema;
  const first: unknown = Array.isArray(schema?.enum) ? schema.enum[0] : undefined;
  if (typeof first === 'string' || typeof first === 'number' || typeof first === 'boolean')
    return whenLiteralText(first);
  if (field.schema?.type === 'boolean') return 'False';
  if (field.schema?.type === 'number' || field.schema?.type === 'integer') return '0';
  return '';
}

/** Untrusted annotations use the same typed comparison grammar as visual Jinja. */
export function formComparison(
  value: unknown,
  fields: readonly ComparisonField[],
): WhenComparison | null {
  const raw = schemaObject(value);
  if (
    !raw ||
    Object.keys(raw).length !== 3 ||
    Object.keys(raw).some((key) => !['field', 'operator', 'literal'].includes(key)) ||
    !Object.hasOwn(raw, 'literal') ||
    typeof raw.field !== 'string' ||
    !/^[A-Za-z_]\w*$/.test(raw.field) ||
    raw.field.startsWith('__')
  )
    return null;
  const field = fields.find((entry) => entry.name === raw.field);
  if (
    !field ||
    !whenOperators(field).includes(raw.operator as WhenOperator) ||
    !validLiteral(field, raw.literal)
  )
    return null;
  return { field: raw.field, operator: raw.operator as WhenOperator, literal: raw.literal };
}

export function comparisonMatches(comparison: WhenComparison, value: unknown): boolean {
  if (value === undefined || value === null) return false;
  const { operator, literal } = comparison;
  if (operator === 'in' || operator === 'not in') {
    if (!Array.isArray(value)) return false;
    return operator === 'in' ? value.includes(literal) : !value.includes(literal);
  }
  if (typeof value !== typeof literal) return false;
  switch (operator) {
    case '==':
      return value === literal;
    case '!=':
      return value !== literal;
    case '>':
      return typeof value === 'number' && typeof literal === 'number' && value > literal;
    case '>=':
      return typeof value === 'number' && typeof literal === 'number' && value >= literal;
    case '<':
      return typeof value === 'number' && typeof literal === 'number' && value < literal;
    case '<=':
      return typeof value === 'number' && typeof literal === 'number' && value <= literal;
  }
}

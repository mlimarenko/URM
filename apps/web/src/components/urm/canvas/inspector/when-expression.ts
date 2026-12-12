import type { RunFormField } from './types';
import {
  formComparison,
  whenLiteralText,
  type WhenComparison,
} from '@/components/forms/form-comparison';

export function serializeWhen(comparison: WhenComparison): string {
  const literal =
    typeof comparison.literal === 'boolean'
      ? whenLiteralText(comparison.literal)
      : JSON.stringify(comparison.literal);
  const reference = `form.${comparison.field}`;
  return comparison.operator === 'in' || comparison.operator === 'not in'
    ? `${literal} ${comparison.operator} ${reference}`
    : `${reference} ${comparison.operator} ${literal}`;
}

function parseLiteral(text: string): string | number | boolean | null {
  if (text === 'True') return true;
  if (text === 'False') return false;
  try {
    const value: unknown = JSON.parse(text);
    return typeof value === 'string' ||
      typeof value === 'boolean' ||
      (typeof value === 'number' && Number.isFinite(value))
      ? value
      : null;
  } catch {
    return null;
  } // Unrecognized Jinja stays in the advanced editor unchanged.
}

/** Only exactly representable expressions enter the visual editor; no AST or rewriting. */
export function parseWhen(value: string, fields: readonly RunFormField[]): WhenComparison | null {
  const scalar = /^form\.([A-Za-z_]\w*) (==|!=|>=|<=|>|<) (.+)$/.exec(value);
  const membership = /^(.+?) (not in|in) form\.([A-Za-z_]\w*)$/.exec(value);
  const name = scalar?.[1] ?? membership?.[3];
  const operator = scalar?.[2] ?? membership?.[2];
  const text = scalar?.[3] ?? membership?.[1];
  if (!name || !operator || !text) return null;
  const literal = parseLiteral(text);
  const comparison = formComparison({ field: name, operator, literal }, fields);
  return comparison && serializeWhen(comparison) === value ? comparison : null;
}

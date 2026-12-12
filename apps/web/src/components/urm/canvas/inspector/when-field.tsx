import type { Violation } from '@/api';
import { useContext, useEffect, useState } from 'react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { useText } from '@/i18n/messages';
import { enumLabels, schemaObject } from '@/components/forms/schema-model';
import { parseWhen, serializeWhen } from './when-expression';
import {
  whenLiteral,
  whenOperators,
  whenLiteralText,
  initialWhenLiteral,
  type WhenOperator,
} from '@/components/forms/form-comparison';
import { BindingField } from './binding-field';
import { FieldDiagnostics } from './field-diagnostics';
import type { ReferenceGroup } from './references';
import type { EditorAction } from '../model/editor-state';
import { SaveGuardContext } from './save-guard';
import type { RunFormField } from './types';

function operatorLabel(operator: WhenOperator, t: ReturnType<typeof useText>): string {
  switch (operator) {
    case '==':
      return t('canvasWhenEquals');
    case '!=':
      return t('canvasWhenNotEquals');
    case 'in':
      return t('canvasWhenContains');
    case 'not in':
      return t('canvasWhenNotContains');
    default:
      return operator;
  }
}

function WhenLiteralControl({
  field,
  label,
  value,
  invalid,
  describedBy,
  onChange,
}: Readonly<{
  field: RunFormField;
  label: string;
  value: string;
  invalid: boolean;
  describedBy: string;
  onChange: (value: string) => void;
}>) {
  const t = useText();
  const schema = field.schema?.type === 'array' ? schemaObject(field.schema.items) : field.schema;
  const enumValues = Array.isArray(schema?.enum) ? schema.enum : [];
  const labels = schema ? enumLabels(schema) : undefined;
  const boolean = field.schema?.type === 'boolean';
  if (boolean || enumValues.length > 0)
    return (
      <select
        aria-label={label}
        className="h-8 rounded-md border border-input bg-background px-2"
        value={value}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      >
        <option value="" disabled>
          —
        </option>
        {boolean ? (
          <>
            <option value="True">{t('canvasWhenTrue')}</option>
            <option value="False">{t('canvasWhenFalse')}</option>
          </>
        ) : (
          enumValues.map((entry, row) => (
            <option key={String(entry)} value={String(entry)}>
              {labels?.[row] ?? String(entry)}
            </option>
          ))
        )}
      </select>
    );
  const numeric = field.schema?.type === 'number' || field.schema?.type === 'integer';
  return (
    <Input
      aria-label={label}
      inputMode={numeric ? 'decimal' : undefined}
      value={value}
      aria-describedby={invalid ? `${describedBy}-literal` : describedBy}
      aria-invalid={invalid}
      onChange={(event) => {
        onChange(event.target.value);
      }}
    />
  );
}

/**
 * Одно условие перехода (`when`) с подсказкой и диагностикой поля. Общий для
 * инспектора связи и инспектора условия: правка уходит как `setEdgeWhen` с
 * ключом коалесценции, поэтому серия нажатий — один шаг отмены.
 */
export function WhenField({
  index,
  label,
  value,
  references,
  describedBy,
  violations,
  dispatch,
}: Readonly<{
  index: number;
  label: string;
  value: string;
  references: readonly ReferenceGroup[];
  describedBy: string;
  violations: readonly Violation[];
  dispatch: (action: EditorAction) => void;
}>) {
  const t = useText();
  const fields = (references.find((group) => group.namespace === 'form')?.fields ?? []).filter(
    (field) =>
      !field.secret && whenOperators(field).length > 0 && /^[A-Za-z_]\w*$/.test(field.name),
  );
  const parsed = parseWhen(value, fields);
  const [advanced, setAdvanced] = useState(false);
  const [fieldName, setFieldName] = useState('');
  const [draft, setDraft] = useState<{ source: string; value: string; valid: boolean } | null>(
    null,
  );
  const [operatorChoice, setOperatorChoice] = useState<WhenOperator | null>(null);
  const field = fields.find((entry) => entry.name === (parsed?.field ?? fieldName)) ?? fields[0];
  const visual = !advanced && (value === '' || parsed !== null) && field !== undefined;
  const write = (next: string) => {
    dispatch({
      type: 'setEdgeWhen',
      index,
      when: next === '' ? undefined : next,
      coalesceKey: `edge-${String(index)}.when`,
    });
  };
  const operator =
    parsed?.operator ?? operatorChoice ?? (field ? whenOperators(field)[0] : '==') ?? '==';
  const persistedLiteral = whenLiteralText(parsed?.literal);
  const literalValue = draft?.source === value ? draft.value : persistedLiteral;
  const invalid = draft?.source === value && !draft.valid;
  const registerSaveGuard = useContext(SaveGuardContext);
  useEffect(
    () => registerSaveGuard?.({ guard: () => !invalid, hasDraft: invalid }),
    [invalid, registerSaveGuard],
  );
  const emit = (nextOperator: WhenOperator, input: string) => {
    if (!field) return;
    const literal = whenLiteral(field, input);
    const next =
      literal === null
        ? null
        : serializeWhen({ field: field.name, operator: nextOperator, literal });
    setDraft({ source: next ?? value, value: input, valid: literal !== null });
    if (next !== null) write(next);
  };
  return (
    <>
      <div className="flex flex-col gap-2">
        {fields.length > 0 ? (
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={invalid || (!visual && value !== '' && parsed === null)}
            onClick={() => {
              setAdvanced(!advanced);
            }}
          >
            {visual ? t('canvasWhenAdvanced') : t('canvasWhenVisual')}
          </Button>
        ) : null}
        {visual ? (
          <div className="flex flex-col gap-2" aria-label={label}>
            <label className="flex flex-col gap-1 text-xs">
              {t('canvasWhenField')}
              <select
                aria-label={`${label}: ${t('canvasWhenField')}`}
                className="h-8 rounded-md border border-input bg-background px-2"
                value={field.name}
                onChange={(event) => {
                  setFieldName(event.target.value);
                  setDraft(null);
                  setOperatorChoice(null);
                  const nextField = fields.find((entry) => entry.name === event.target.value);
                  if (!nextField) return;
                  const initial = initialWhenLiteral(nextField);
                  const literal = whenLiteral(nextField, initial);
                  const nextOperator = whenOperators(nextField)[0];
                  if (literal !== null && nextOperator)
                    write(
                      serializeWhen({ field: nextField.name, operator: nextOperator, literal }),
                    );
                }}
              >
                {fields.map((entry) => (
                  <option key={entry.name} value={entry.name}>
                    {typeof entry.schema?.title === 'string' ? entry.schema.title : entry.name}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1 text-xs">
              {t('canvasWhenOperator')}
              <select
                aria-label={`${label}: ${t('canvasWhenOperator')}`}
                className="h-8 rounded-md border border-input bg-background px-2"
                value={operator}
                onChange={(event) => {
                  setOperatorChoice(event.target.value as WhenOperator);
                  emit(event.target.value as WhenOperator, literalValue);
                }}
              >
                {whenOperators(field).map((op) => (
                  <option key={op} value={op}>
                    {operatorLabel(op, t)}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1 text-xs">
              {t('canvasWhenValue')}
              <WhenLiteralControl
                field={field}
                label={`${label}: ${t('canvasWhenValue')}`}
                value={literalValue}
                invalid={invalid}
                describedBy={describedBy}
                onChange={(input) => {
                  emit(operator, input);
                }}
              />
            </label>
          </div>
        ) : (
          <BindingField
            label={label}
            mode="bare"
            value={value}
            references={references}
            describedBy={describedBy}
            onChange={(next) => {
              write(next);
            }}
          />
        )}
      </div>
      {invalid ? (
        <p id={`${describedBy}-literal`} role="alert" className="text-xs text-danger">
          {t('canvasWhenValueInvalid')}
        </p>
      ) : null}
      <FieldDiagnostics id={describedBy} violations={violations} />
    </>
  );
}

import { cloneElement, useState, type ReactElement } from 'react';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { BindingField } from './binding-field';
import type { ReferenceGroup } from './references';
import { schemaBindingType } from '@/components/forms/schema-model';

function literalFits(value: unknown, schema: unknown, root: unknown): boolean {
  if (value === undefined) return true;
  const proof = schemaBindingType(schema, root);
  if (!proof) return false;
  if (Array.isArray(value))
    return proof.kinds.includes('array') && value.every((item) => typeof item === 'string');
  if (value === null) return proof.kinds.includes('null');
  if (typeof value === 'number')
    return (
      Number.isFinite(value) &&
      (proof.kinds.includes('number') ||
        (proof.kinds.includes('integer') && Number.isSafeInteger(value)))
    );
  return proof.kinds.includes(typeof value);
}

interface FieldDrafts {
  context: string;
  observed: unknown;
  bindingMode: boolean;
  literal: unknown;
  binding: string;
  emitted?: { value: unknown };
}

function currentDrafts(value: unknown, context: string): FieldDrafts {
  const bindingMode = typeof value === 'string' && /{{|{%|{#/.test(value);
  return {
    context,
    observed: value,
    bindingMode,
    literal: bindingMode ? undefined : value,
    binding: bindingMode ? value : '',
  };
}

/** Reconcile graph restores without mistaking our own mode writes for external edits. */
function reconcileDrafts(drafts: FieldDrafts, value: unknown, context: string): FieldDrafts {
  if (drafts.context !== context) return currentDrafts(value, context);
  if (Object.is(drafts.observed, value)) return drafts;
  if (drafts.emitted && Object.is(drafts.emitted.value, value)) {
    return {
      context,
      observed: value,
      bindingMode: drafts.bindingMode,
      literal: drafts.literal,
      binding: drafts.binding,
    };
  }
  return currentDrafts(value, context);
}

/** Composition around the canonical literal control; graph bindings stay strings. */
export function ActionBindingField({
  title,
  value,
  onChange,
  literal,
  references,
  describedBy,
  invalid,
  schema,
  root,
  contextKey = '',
}: Readonly<{
  title: string;
  value: unknown;
  onChange: (value: unknown) => void;
  literal: ReactElement<{ onChange: (value: unknown) => void }>;
  references: readonly ReferenceGroup[];
  describedBy?: string | undefined;
  invalid?: boolean | undefined;
  schema: unknown;
  root: unknown;
  contextKey?: string;
}>) {
  const t = useText();
  // Schema contents, not recreated object identity, define a logical field.
  const context = JSON.stringify([contextKey, schema, root]);
  const [drafts, setDrafts] = useState(() => currentDrafts(value, context));
  const reconciled = reconcileDrafts(drafts, value, context);
  if (reconciled !== drafts) setDrafts(reconciled);
  const mode = reconciled.bindingMode;
  const unsupportedLiteral = !mode && !literalFits(value, schema, root);
  const emitBinding = (next: string) => {
    setDrafts({ ...reconciled, binding: next, emitted: { value: next } });
    onChange(next);
  };
  const emitLiteral = (next: unknown) => {
    setDrafts({ ...reconciled, literal: next, emitted: { value: next } });
    onChange(next);
  };
  const switchMode = (next: boolean) => {
    if (next === mode) return;
    const saved = mode
      ? { ...reconciled, binding: typeof value === 'string' ? value : '' }
      : { ...reconciled, literal: value };
    const nextValue = next ? saved.binding : saved.literal;
    setDrafts({ ...saved, bindingMode: next, emitted: { value: nextValue } });
    onChange(nextValue);
  };
  return (
    <div className="flex min-w-0 flex-col gap-2">
      {mode ? (
        <span className="text-xs text-foreground [overflow-wrap:anywhere]">{title}</span>
      ) : null}
      <fieldset
        aria-label={t('inspectorBindingMode', { field: title })}
        className="m-0 flex flex-wrap gap-2 border-0 p-0"
      >
        <Button
          type="button"
          size="sm"
          variant={mode ? 'outline' : 'secondary'}
          aria-pressed={!mode}
          onClick={() => {
            switchMode(false);
          }}
        >
          {t('inspectorBindingLiteral')}
        </Button>
        <Button
          type="button"
          size="sm"
          variant={mode ? 'secondary' : 'outline'}
          aria-pressed={mode}
          onClick={() => {
            switchMode(true);
          }}
        >
          {t('inspectorBindingReference')}
        </Button>
      </fieldset>
      {unsupportedLiteral ? (
        <p role="alert" className="text-xs text-danger">
          {t('inspectorBindingLiteralInvalid')}
        </p>
      ) : null}
      {mode ? (
        <BindingField
          label={title}
          value={typeof value === 'string' ? value : ''}
          onChange={emitBinding}
          references={references}
          describedBy={describedBy}
          invalid={invalid}
          insertion="replace"
        />
      ) : (
        cloneElement(literal, { onChange: emitLiteral })
      )}
    </div>
  );
}

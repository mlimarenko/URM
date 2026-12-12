import { Plus, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { useText } from '@/i18n/messages';
import { BindingField } from './binding-field';
import { FieldDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import { fieldPathKey } from '../model/diagnostics';
import type { NodePanelProps } from './types';

/** Next unused `value_<n>` key, mirroring the node id convention. */
function nextValueKey(values: Record<string, unknown>): string {
  let counter = 1;
  while (Object.hasOwn(values, `value_${String(counter)}`)) counter += 1;
  return `value_${String(counter)}`;
}

/**
 * Set node: named `values` rows written into `vars` at run time. The value is a
 * template, so a row may read `form.*` / `steps.*` / earlier `vars.*`.
 */
export function SetInspector({
  node,
  index,
  references,
  fieldViolations,
  onUpdate,
}: Readonly<NodePanelProps>) {
  const t = useText();
  const values = node.values ?? {};

  const rename = (oldKey: string, newKey: string) => {
    if (newKey === '' || (newKey !== oldKey && Object.hasOwn(values, newKey))) return;
    const next: Record<string, unknown> = {};
    for (const [key, value] of Object.entries(values)) {
      next[key === oldKey ? newKey : key] = value;
    }
    onUpdate({ values: next }, `node:${node.id}:values.${oldKey}`);
  };

  return (
    <div className="space-y-3">
      <p className="text-xs font-medium text-foreground">{t('inspectorSetValues')}</p>
      {Object.entries(values).map(([key, value], row) => {
        const nameErrorId = fieldErrorId(`${node.id}-${String(index)}`, `values-${key}`);
        return (
          <div key={`${String(row)}-${key}`} className="space-y-1">
            <div className="flex gap-2">
              <Input
                aria-label={t('inspectorValueName', { row: row + 1 })}
                value={key}
                onChange={(event) => {
                  rename(key, event.target.value);
                }}
              />
              <Button
                type="button"
                size="sm"
                variant="ghost"
                aria-label={t('inspectorRemoveValue', { row: key })}
                onClick={() => {
                  const next = Object.fromEntries(
                    Object.entries(values).filter(([name]) => name !== key),
                  );
                  onUpdate({ values: next }, `node:${node.id}:values.${key}`);
                }}
              >
                <X className="size-4" aria-hidden="true" />
              </Button>
            </div>
            <BindingField
              label={t('inspectorValueValue', { row: row + 1 })}
              mode="template"
              value={typeof value === 'string' ? value : JSON.stringify(value)}
              references={references}
              describedBy={nameErrorId}
              onChange={(next) => {
                onUpdate({ values: { ...values, [key]: next } }, `node:${node.id}:values.${key}`);
              }}
            />
            <FieldDiagnostics
              id={nameErrorId}
              violations={fieldViolations.get(fieldPathKey(['values', key])) ?? []}
            />
          </div>
        );
      })}
      <Button
        type="button"
        size="sm"
        variant="outline"
        onClick={() => {
          onUpdate({ values: { ...values, [nextValueKey(values)]: '' } }, `node:${node.id}:values`);
        }}
      >
        <Plus className="size-4" aria-hidden="true" />
        {t('inspectorAddValue')}
      </Button>
    </div>
  );
}

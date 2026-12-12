import { useState } from 'react';
import { useText } from '@/i18n/messages';
import { SchemaForm } from './schema-form';
import { initialFormValues, schemaObject, type JsonObject } from './schema-model';

function isSecretField(field: JsonObject): boolean {
  return (
    field.writeOnly === true || field.format === 'password' || field.format === 'urm-secret-ref'
  );
}

/** Имена secret-полей верхнего уровня плоской схемы формы. */
function secretFieldNames(schema: unknown): string[] {
  const root = schemaObject(schema);
  const properties = schemaObject(root?.properties) ?? {};
  return Object.entries(properties)
    .filter(([, child]) => {
      const field = schemaObject(child);
      return field ? isSecretField(field) : false;
    })
    .map(([key]) => key);
}

function FormPreviewBody({ schema, readOnly }: Readonly<{ schema: unknown; readOnly: boolean }>) {
  const t = useText();
  const names = secretFieldNames(schema);
  // Значения предпросмотра живут только локально: они не уходят в API и
  // сбрасываются при смене схемы (компонент пересоздаётся по key). Умолчания
  // секретов отбрасываются, чтобы не показать сохранённое значение.
  const [value, setValue] = useState<JsonObject>(() => initialFormValues(schema));
  return (
    <div className="space-y-3">
      <fieldset disabled={readOnly} className="min-w-0 space-y-3 border-0 p-0">
        <SchemaForm
          schema={schema}
          value={value}
          onChange={setValue}
          secretNames={[]}
          attempted={false}
          secretMode="value"
        />
      </fieldset>
      {names.length ? (
        <p className="text-xs text-muted-foreground">{t('formPreviewSecretNote')}</p>
      ) : null}
    </div>
  );
}

/**
 * Предпросмотр формы: та же схема-форма, что и в источниках, но сырые
 * значения секретов вводятся локально и никогда не сохраняются. При смене
 * схемы значение сбрасывается к умолчаниям — без циклов setState в эффектах.
 */
export function FormPreview({
  schema,
  readOnly = false,
}: Readonly<{ schema: unknown; readOnly?: boolean }>) {
  const signature = JSON.stringify(schema ?? null);
  return <FormPreviewBody key={signature} schema={schema} readOnly={readOnly} />;
}

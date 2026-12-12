import { useState } from 'react';
import type { ProcessBody, ActionDefinition } from '@/api';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { EnumSelect } from './enum-select';
import { graphLiterals, copyGraphLiteral } from './launch-form-model';
import type { FormDraft } from './form-editor-model';

export function GraphLiteralPicker({
  body,
  catalog,
  draft,
  onChange,
}: Readonly<{
  body: ProcessBody;
  catalog: readonly ActionDefinition[] | undefined;
  draft: FormDraft;
  onChange: (draft: FormDraft) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const [literalId, setLiteralId] = useState('');
  const [fieldKey, setFieldKey] = useState('');
  const literals = graphLiterals(body, catalog, language);
  const literal = literals.find((entry) => entry.id === literalId);
  const field = draft.fields.find((entry) => entry.uiKey === fieldKey);
  const copy = (destination: 'default' | 'choices') =>
    field && literal ? copyGraphLiteral(field, literal, destination) : null;
  return (
    <section className="flex min-w-0 flex-col gap-2" aria-label={t('launchFormCopyLiteral')}>
      <h3 className="text-sm font-medium">{t('launchFormCopyLiteral')}</h3>
      <EnumSelect
        options={literals.map((entry) => entry.id)}
        labels={literals.map((entry) => entry.label)}
        value={literalId}
        onChange={setLiteralId}
        label={t('launchFormCopyLiteral')}
        placeholder={t('schemaChooseValue')}
      />
      <EnumSelect
        options={draft.fields
          .filter((entry) => entry.kind !== 'secret')
          .map((entry) => entry.uiKey)}
        labels={draft.fields
          .filter((entry) => entry.kind !== 'secret')
          .map((entry) => entry.title || entry.name)}
        value={fieldKey}
        onChange={setFieldKey}
        label={t('launchFormCopyTarget')}
        placeholder={t('schemaChooseValue')}
      />
      <div className="flex flex-wrap gap-2">
        {(['default', 'choices'] as const).map((destination) => (
          <Button
            key={destination}
            type="button"
            variant="outline"
            disabled={!copy(destination)}
            onClick={() => {
              const next = copy(destination);
              if (next)
                onChange({
                  ...draft,
                  fields: draft.fields.map((entry) => (entry.uiKey === fieldKey ? next : entry)),
                });
            }}
          >
            {t(destination === 'default' ? 'launchFormCopyDefault' : 'launchFormCopyChoices')}
          </Button>
        ))}
      </div>
    </section>
  );
}

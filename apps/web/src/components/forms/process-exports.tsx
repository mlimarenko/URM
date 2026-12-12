import { useContext, useLayoutEffect, useState } from 'react';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { useText } from '@/i18n/messages';
import { ActionBindingField } from '@/components/urm/canvas/inspector/action-binding-field';
import {
  SaveGuardContext,
  useAuthoringValidity,
} from '@/components/urm/canvas/inspector/save-guard';
import type { ReferenceGroup } from '@/components/urm/canvas/inspector/references';
import { FormEditor } from './form-editor';
import {
  formDraftFromSchema,
  formDraftProblem,
  formSchemaFromDraft,
  FORM_DRAFT_PROBLEM_MESSAGES,
} from './form-editor-model';
import { SchemaForm, type SchemaFieldDecoration } from './schema-form';
import { schemaObject } from './schema-model';

export type ExportReferences = (destination: {
  schema: unknown;
  root: unknown;
  path: readonly string[];
}) => readonly ReferenceGroup[];

function ExportField({
  path,
  schema,
  root,
  references,
  ...field
}: Readonly<SchemaFieldDecoration & { references: ExportReferences }>) {
  return (
    <ActionBindingField
      {...field}
      contextKey={path.join('/')}
      schema={schema}
      root={root}
      references={references({ schema, root, path })}
    />
  );
}

function ExportDraft({
  schema,
  outputs,
  readOnly,
  references,
  onApply,
  onClose,
}: Readonly<{
  schema: Record<string, unknown> | undefined;
  outputs: Record<string, unknown> | undefined;
  readOnly: boolean;
  references: ExportReferences;
  onApply: (schema: Record<string, unknown>, outputs: Record<string, unknown>) => void;
  onClose: () => void;
}>) {
  const t = useText();
  const register = useContext(SaveGuardContext);
  const { invalid, registerInvalidDraft } = useAuthoringValidity();
  const [draft, setDraft] = useState(() => formDraftFromSchema(schema ?? { title: 'Outputs' }));
  const [values, setValues] = useState<Record<string, unknown>>(() => outputs ?? {});
  const [changed, setChanged] = useState(false);
  const problem = formDraftProblem(draft);
  const secret = draft.fields.some((field) => {
    const item = schemaObject(field.base.items);
    return (
      field.kind === 'secret' ||
      field.base.writeOnly === true ||
      ['password', 'urm-secret-ref'].includes(String(field.base.format)) ||
      item?.writeOnly === true ||
      ['password', 'urm-secret-ref'].includes(String(item?.format))
    );
  });
  const valid = !problem && !secret;
  const nextSchema = valid ? formSchemaFromDraft(draft) : null;
  useLayoutEffect(() => {
    if (!register || !changed || readOnly) return;
    return register({ hasDraft: true, guard: () => false });
  }, [register, changed, readOnly]);
  return (
    <div className="flex min-h-0 flex-col gap-3 overflow-y-auto">
      <FormEditor
        draft={draft}
        readOnly={readOnly}
        allowSecret={false}
        onChange={(next) => {
          setDraft(next);
          setChanged(true);
        }}
      />
      {problem ? <p role="alert">{t(FORM_DRAFT_PROBLEM_MESSAGES[problem])}</p> : null}
      {secret ? <p role="alert">{t('exportSecretInvalid')}</p> : null}
      {nextSchema ? (
        <fieldset disabled={readOnly} className="m-0 min-w-0 border-0 p-0">
          <SchemaForm
            schema={nextSchema}
            value={values}
            secretNames={[]}
            attempted={false}
            registerInvalidDraft={registerInvalidDraft}
            fieldDecoration={{ component: ExportField, props: { references } }}
            onChange={(next) => {
              setValues(next);
              setChanged(true);
            }}
          />
        </fieldset>
      ) : null}
      {changed ? <p className="text-xs text-muted-foreground">{t('exportDraftPending')}</p> : null}
      <div className="flex justify-end gap-2">
        <Button type="button" variant="outline" onClick={onClose}>
          {t('cancel')}
        </Button>
        {!readOnly ? (
          <Button
            type="button"
            disabled={!nextSchema || invalid}
            onClick={() => {
              if (!nextSchema || invalid) return;
              const names = new Set(draft.fields.map((field) => field.name.trim()));
              onApply(
                nextSchema,
                Object.fromEntries(
                  Object.entries(values).filter(
                    ([key, value]) => names.has(key) && value !== undefined,
                  ),
                ),
              );
            }}
          >
            {t('launchFormApply')}
          </Button>
        ) : null}
      </div>
    </div>
  );
}

export function ProcessExports({
  schema,
  outputs,
  readOnly,
  references,
  onChange,
}: Readonly<{
  schema: Record<string, unknown> | undefined;
  outputs: Record<string, unknown> | undefined;
  readOnly: boolean;
  references: ExportReferences;
  onChange: (schema: Record<string, unknown>, outputs: Record<string, unknown>) => void;
}>) {
  const t = useText();
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button type="button" variant="outline" size="sm">
          {t('exportTitle')}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[90dvh] grid-rows-[auto_minmax(0,1fr)] overflow-hidden sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t('exportTitle')}</DialogTitle>
          <DialogDescription>{t('exportDescription')}</DialogDescription>
        </DialogHeader>
        {open ? (
          <ExportDraft
            schema={schema}
            outputs={outputs}
            readOnly={readOnly}
            references={references}
            onClose={() => {
              setOpen(false);
            }}
            onApply={(nextSchema, nextOutputs) => {
              onChange(nextSchema, nextOutputs);
              setOpen(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

import { useState } from 'react';
import type { ProcessNode, Violation, ActionDefinition } from '@/api';
import { BindingField } from './binding-field';
import { SchemaForm, type SchemaFieldDecoration } from '@/components/forms/schema-form';
import { ActionBindingField } from './action-binding-field';
import { useAuthoringValidity } from './save-guard';
import { actionInputsProjection } from './action-inputs';
import type { ReferenceGroup } from './references';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { FormDefinitionEditor } from '@/components/forms/form-definition-editor';
import {
  orderedProperties,
  schemaObject,
  schemaBindingType,
  safeFormLiteral,
} from '@/components/forms/schema-model';
import { useText } from '@/i18n/messages';
import { FieldDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import type { UpdateNode } from './types';
import { referencePath, typedReferences } from './references';

type FormCheck = NonNullable<ProcessNode['checks']>[number];

function checkRowIdentity() {
  // Reducer history retains immutable check objects. Weak keys retain their UI
  // identity through undo/redo without serializing it or retaining discarded graphs.
  const identities = new WeakMap<FormCheck, string>();
  let sequence = 0;
  const key = (check: FormCheck): string => {
    let identity = identities.get(check);
    if (identity === undefined) {
      sequence += 1;
      identity = `check-row-${String(sequence)}`;
      identities.set(check, identity);
    }
    return identity;
  };
  return {
    key,
    edited(previous: FormCheck, next: FormCheck) {
      identities.set(next, key(previous));
    },
  };
}

function CheckInputField({
  title,
  value,
  onChange,
  literal,
  schema,
  root,
  path,
  references,
}: Readonly<SchemaFieldDecoration & { references: readonly ReferenceGroup[] }>) {
  return (
    <ActionBindingField
      contextKey={path.join('/')}
      title={title}
      value={value}
      onChange={onChange}
      literal={literal}
      schema={schema}
      root={root}
      references={typedReferences(references, schema, root)}
    />
  );
}

function FormOutputPaths({ schema, nodeId }: Readonly<{ schema: unknown; nodeId: string }>) {
  const t = useText();
  const fields = orderedProperties(schemaObject(schema) ?? {});
  return (
    <section className="flex min-w-0 flex-col gap-2" aria-label={t('lateFormOutputs')}>
      <h3 className="text-xs font-medium">{t('lateFormOutputs')}</h3>
      <ul className="flex flex-col gap-1 text-xs">
        {fields.map(([name]) => (
          <li key={name}>
            <code className="[overflow-wrap:anywhere]">
              {referencePath('steps', [nodeId, 'output', name])}
            </code>
          </li>
        ))}
      </ul>
    </section>
  );
}

export function FormInspector({
  node,
  index,
  fieldViolations,
  onUpdate,
  catalog = [],
  references = [],
  resolvedSchema,
}: Readonly<{
  node: ProcessNode;
  index: number;
  fieldViolations: ReadonlyMap<string, readonly Violation[]>;
  onUpdate: UpdateNode;
  catalog?: readonly ActionDefinition[] | undefined;
  references?: readonly ReferenceGroup[];
  resolvedSchema?: unknown;
}>) {
  const t = useText();
  const { registerInvalidDraft } = useAuthoringValidity();
  const [open, setOpen] = useState(false);
  const [checkRows] = useState(checkRowIdentity);
  const timeoutId = fieldErrorId(`${node.id}-${String(index)}`, 'timeout');
  const formId = fieldErrorId(`${node.id}-${String(index)}`, 'form');
  const timeoutErrors = fieldViolations.get('timeout') ?? [];
  const timeoutDescription = [
    timeoutId + '-hint',
    ...(timeoutErrors.length ? [timeoutId] : []),
  ].join(' ');
  const inlineTitle =
    node.form?.kind === 'inline' ? schemaObject(node.form.schema)?.title : undefined;
  const formSchema = node.form?.kind === 'inline' ? node.form.schema : schemaObject(resolvedSchema);
  const fields = formSchema
    ? orderedProperties(formSchema).filter(([, raw]) => {
        const field = schemaObject(raw);
        return field && schemaBindingType(raw, formSchema)?.secret === false;
      })
    : [];
  const candidateReferences: readonly ReferenceGroup[] = [
    ...references,
    {
      namespace: 'answer',
      options: fields.map(([name]) => referencePath('answer', [name])),
      types: new Map(
        fields.flatMap(([name, raw]) => {
          const proof = schemaBindingType(raw, formSchema);
          return proof && !proof.secret ? [[referencePath('answer', [name]), proof] as const] : [];
        }),
      ),
    },
  ];
  const eligible = catalog.filter((action) => action.form_check && !action.undo);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <div className="flex min-w-0 flex-col gap-4">
        {!node.form ? (
          <p className="text-sm text-muted-foreground">{t('lateFormMissing')}</p>
        ) : null}
        {node.form?.kind === 'catalog' ? (
          <p className="break-words text-sm">{node.form.name}</p>
        ) : null}
        {typeof inlineTitle === 'string' ? (
          <p className="break-words text-sm">{inlineTitle}</p>
        ) : null}
        <p className="text-xs text-muted-foreground">{t('launchFormPinNote')}</p>
        <DialogTrigger asChild>
          <Button type="button" variant="outline">
            {t('lateFormEdit')}
          </Button>
        </DialogTrigger>
        <FieldDiagnostics id={formId} violations={fieldViolations.get('form') ?? []} />
        <section className="flex min-w-0 flex-col gap-2" aria-label={t('lateFormPrefill')}>
          <h3 className="text-xs font-medium">{t('lateFormPrefill')}</h3>
          {formSchema ? (
            <SchemaForm
              registerInvalidDraft={registerInvalidDraft}
              schema={{ ...formSchema, properties: Object.fromEntries(fields), required: [] }}
              value={node.prefill ?? {}}
              secretNames={[]}
              attempted={false}
              onChange={(values) => {
                const prefill: NonNullable<ProcessNode['prefill']> = {};
                for (const [name, value] of Object.entries(values))
                  if (safeFormLiteral(value)) prefill[name] = value;
                onUpdate({ prefill });
              }}
              fieldDecoration={{ component: CheckInputField, props: { references } }}
            />
          ) : null}
        </section>
        <section className="flex min-w-0 flex-col gap-4" aria-label={t('lateFormChecks')}>
          <h3 className="text-xs font-medium">{t('lateFormChecks')}</h3>
          {(node.checks ?? []).map((check, checkIndex) => {
            const definition = catalog.find((action) => action.name === check.action);
            const update = (change: Partial<typeof check>) => {
              onUpdate({
                checks: (node.checks ?? []).map((item, i) => {
                  if (i !== checkIndex) return item;
                  const next = { ...item, ...change };
                  if (next.when === '') delete next.when;
                  checkRows.edited(item, next);
                  return next;
                }),
              });
            };
            const projection = actionInputsProjection(definition);
            return (
              <div key={checkRows.key(check)} className="flex min-w-0 flex-col gap-2">
                <Input
                  aria-label={t('lateFormCheckId')}
                  value={check.id}
                  onChange={(event) => {
                    update({ id: event.target.value });
                  }}
                />
                <select
                  className="min-w-0 rounded-md border border-input bg-background p-2 text-sm"
                  aria-label={t('lateFormChecks')}
                  value={check.action}
                  onChange={(event) => {
                    update({ action: event.target.value, inputs: {} });
                  }}
                >
                  {!eligible.some((action) => action.name === check.action) ? (
                    <option value={check.action}>{check.action}</option>
                  ) : null}
                  {eligible.map((action) => (
                    <option key={action.name} value={action.name}>
                      {action.name}
                    </option>
                  ))}
                </select>
                {projection.schema ? (
                  <SchemaForm
                    registerInvalidDraft={registerInvalidDraft}
                    secretNames={[]}
                    attempted={false}
                    schema={projection.schema}
                    value={check.inputs ?? {}}
                    onChange={(inputs) => {
                      update({ inputs });
                    }}
                    fieldDecoration={{
                      component: CheckInputField,
                      props: { references: candidateReferences },
                    }}
                  />
                ) : null}
                <BindingField
                  label={t('lateFormCheckWhen')}
                  mode="bare"
                  references={candidateReferences}
                  value={check.when ?? ''}
                  onChange={(when) => {
                    update({ when });
                  }}
                />
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => {
                    onUpdate({ checks: (node.checks ?? []).filter((_, i) => i !== checkIndex) });
                  }}
                >
                  {t('delete')}
                </Button>
              </div>
            );
          })}
          <Button
            type="button"
            variant="outline"
            disabled={!eligible.length || (node.checks?.length ?? 0) >= 32}
            onClick={() => {
              const checks = node.checks ?? [];
              let ordinal = 1;
              while (checks.some((check) => check.id === `check_${String(ordinal)}`)) ordinal++;
              onUpdate({
                checks: [
                  ...checks,
                  { id: `check_${String(ordinal)}`, action: eligible[0]?.name ?? '', inputs: {} },
                ],
              });
            }}
          >
            {t('lateFormAddCheck')}
          </Button>
        </section>
        {node.form?.kind === 'inline' ? (
          <FormOutputPaths schema={node.form.schema} nodeId={node.id} />
        ) : null}
        <label className="flex flex-col gap-2">
          <span className="text-xs">{t('lateFormTimeout')}</span>
          <Input
            aria-label={t('lateFormTimeout')}
            aria-describedby={timeoutDescription}
            aria-invalid={timeoutErrors.length > 0}
            value={node.timeout ?? ''}
            onChange={(event) => {
              onUpdate(
                { timeout: event.target.value === '' ? undefined : event.target.value },
                `node:${node.id}:timeout`,
              );
            }}
          />
          <span id={`${timeoutId}-hint`} className="text-xs text-muted-foreground">
            {t('lateFormTimeoutHint')}
          </span>
        </label>
        <FieldDiagnostics id={timeoutId} violations={timeoutErrors} />
        <DialogContent className="max-h-[90dvh] grid-rows-[auto_minmax(0,1fr)] overflow-hidden sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>{t('lateFormTitle')}</DialogTitle>
            <DialogDescription>{t('lateFormDescription')}</DialogDescription>
          </DialogHeader>
          {open ? (
            <FormDefinitionEditor
              value={node.form}
              readOnly={false}
              title={node.id}
              missingMessage={t('lateFormMissing')}
              schemaAccessory={{ component: FormOutputPaths, props: { nodeId: node.id } }}
              onClose={() => {
                setOpen(false);
              }}
              onApply={(form) => {
                onUpdate({ form });
                setOpen(false);
              }}
            />
          ) : null}
        </DialogContent>
      </div>
    </Dialog>
  );
}

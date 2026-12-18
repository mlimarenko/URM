import { useState } from 'react';
import type { ProcessBody, ProcessNode, TemplateListItem, Violation } from '@/api';
import { SchemaForm, type SchemaFieldDecoration } from '@/components/forms/schema-form';
import {
  schemaBindingType,
  schemaObject,
  supportsSchema,
  type JsonObject,
} from '@/components/forms/schema-model';
import { Button } from '@/components/ui/button';
import { EnumSelect } from '@/components/forms/enum-select';
import { optionsWithCurrent } from '@/components/forms/enum-select-options';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useText } from '@/i18n/messages';
import { fieldPathKey } from '../model/diagnostics';
import { NodeEntryBindingField } from './node-entry-binding-field';
import { useAuthoringValidity } from './save-guard';
import { useChildCatalog, type ChildInterface } from './child-catalog';
import { FieldDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import type { ActionCatalog, RunFormField, UpdateNode } from './types';

interface BindingContext {
  body: ProcessBody;
  nodeId: string;
  childName: string;
  catalog: ActionCatalog;
  formFields: readonly RunFormField[];
  lateFormSchemas: ReadonlyMap<string, unknown> | undefined;
  fieldViolations: ReadonlyMap<string, readonly Violation[]>;
}

function ChildInput({
  body,
  nodeId,
  childName,
  catalog,
  formFields,
  lateFormSchemas,
  fieldViolations,
  path,
  title,
  value,
  onChange,
  literal,
  schema,
  root,
}: Readonly<SchemaFieldDecoration & BindingContext>) {
  return (
    <div className="min-w-0">
      <NodeEntryBindingField
        body={body}
        nodeId={nodeId}
        catalog={catalog}
        formFields={formFields}
        lateFormSchemas={lateFormSchemas}
        fieldViolations={fieldViolations}
        contextKey={JSON.stringify([nodeId, childName, path])}
        title={title}
        value={value}
        onChange={onChange}
        literal={literal}
        schema={schema}
        root={root}
        path={path}
      />
    </div>
  );
}

function safeInputSchema(schema: Record<string, unknown>): boolean {
  const properties = schemaObject(schema.properties);
  return (
    schema.type === 'object' &&
    properties !== null &&
    supportsSchema(schema) &&
    Object.values(properties).every((property) => {
      const type = schemaBindingType(property, schema);
      return type !== null && !type.secret;
    })
  );
}

/** Child inputs: schema form, unknown-key warning and the child's revision note. */
function ChildSummary({
  child,
  current,
  pending,
  error,
}: Readonly<{
  child: ChildInterface;
  current: TemplateListItem | undefined;
  pending: boolean;
  error: boolean;
}>) {
  const t = useText();
  return (
    <>
      <p className="text-xs text-muted-foreground">
        {t(child.frozen ? 'childFrozenRevision' : 'childRevision', { revision: child.revision })}
      </p>
      {child.frozen && current && current.revision !== child.revision ? (
        <p className="text-xs text-muted-foreground">
          {t('childCurrentRevision', { revision: current.revision })}
        </p>
      ) : null}
      {child.frozen && !current && !pending && !error ? (
        <p className="text-xs text-muted-foreground">{t('childCurrentUnavailable')}</p>
      ) : null}
    </>
  );
}

function ChildInputPanel({
  node,
  child,
  unknownInputs,
  context,
  onUpdate,
  registerInvalidDraft,
}: Readonly<{
  node: ProcessNode;
  child: ChildInterface;
  unknownInputs: readonly string[];
  context: BindingContext;
  onUpdate: UpdateNode;
  registerInvalidDraft: () => () => void;
}>) {
  const t = useText();
  return (
    <section className="flex min-w-0 flex-col gap-2" aria-label={t('childInputs')}>
      <h3 className="text-xs font-medium">{t('childInputs')}</h3>
      {unknownInputs.length > 0 ? (
        <div className="flex min-w-0 flex-col gap-2">
          <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
            {t('childUnknownInputs', { names: unknownInputs.join(', ') })}
          </p>
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              onUpdate({
                inputs: Object.fromEntries(
                  Object.entries(node.inputs ?? {}).filter(([key]) => !unknownInputs.includes(key)),
                ),
              });
            }}
          >
            {t('childRemoveUnknownInputs')}
          </Button>
        </div>
      ) : null}
      {safeInputSchema(child.inputsSchema) ? (
        <SchemaForm
          registerInvalidDraft={registerInvalidDraft}
          schema={child.inputsSchema}
          value={node.inputs ?? {}}
          onChange={(inputs) => {
            onUpdate({ inputs });
          }}
          attempted={false}
          secretNames={[]}
          fieldAttributes={(path) => {
            const key = fieldPathKey(['inputs', ...path]);
            return (context.fieldViolations.get(key)?.length ?? 0) > 0
              ? { 'aria-invalid': true, 'aria-describedby': fieldErrorId(context.nodeId, key) }
              : {};
          }}
          fieldDecoration={{ component: ChildInput, props: context }}
        />
      ) : (
        <p role="alert" className="text-xs text-danger">
          {t('childUnavailable')}
        </p>
      )}
    </section>
  );
}

/** Input keys the child schema no longer declares. */
function unknownInputKeys(node: ProcessNode, properties: JsonObject | null): string[] {
  if (properties === null) return [];
  return Object.keys(node.inputs ?? {}).filter((key) => !Object.hasOwn(properties, key));
}

/** Diagnostics for input keys the child schema does not declare. */
function unmatchedInputViolations(
  properties: JsonObject | null,
  fieldViolations: ReadonlyMap<string, readonly Violation[]>,
): [string, readonly Violation[]][] {
  const unmatched: [string, readonly Violation[]][] = [];
  for (const [path, violations] of fieldViolations.entries()) {
    if (!path.startsWith('inputs/')) continue;
    if (properties === null) {
      unmatched.push([path, violations]);
      continue;
    }
    if (!Object.keys(properties).some((name) => path === fieldPathKey(['inputs', name])))
      unmatched.push([path, violations]);
  }
  return unmatched;
}

export function SubflowInspector({
  node,
  body,
  catalog,
  formFields,
  lateFormSchemas,
  fieldViolations,
  onUpdate,
}: Readonly<{
  node: ProcessNode;
  body: ProcessBody;
  catalog: ActionCatalog;
  formFields: readonly RunFormField[];
  lateFormSchemas: ReadonlyMap<string, unknown> | undefined;
  fieldViolations: ReadonlyMap<string, readonly Violation[]>;
  onUpdate: UpdateNode;
}>) {
  const t = useText();
  const { registerInvalidDraft } = useAuthoringValidity();
  const children = useChildCatalog();
  const child = children.interfaces.get(node.id);
  const [choice, setChoice] = useState<string | null>(null);
  const templateErrors = fieldViolations.get('template') ?? [];
  const templateErrorId = fieldErrorId(node.id, 'template');
  const apply = (name: string) => {
    onUpdate({ template: name, inputs: {} });
    setChoice(null);
  };
  const selected = node.template ?? '';
  const current = children.options.find((item) => item.name === selected);
  const templateChoice = optionsWithCurrent({
    choices: children.options.map((item) => item.name),
    current: selected,
    labels: children.options.map((item) => `${item.display_title} (${item.name})`),
  });
  const properties = schemaObject(child?.inputsSchema.properties);
  const unknownInputs = unknownInputKeys(node, properties);
  const unmatched = unmatchedInputViolations(properties, fieldViolations);
  return (
    <div className="flex min-w-0 flex-col gap-3">
      <label className="flex min-w-0 flex-col gap-1 text-xs" htmlFor={`${node.id}-child-template`}>
        {t('childSelect')}
        <EnumSelect
          options={['', ...templateChoice.options]}
          labels={[t('childChoose'), ...templateChoice.labels]}
          value={selected}
          label={t('childSelect')}
          placeholder={t('childChoose')}
          attributes={{
            id: `${node.id}-child-template`,
            'aria-invalid': templateErrors.length > 0,
            'aria-describedby': templateErrors.length ? templateErrorId : undefined,
          }}
          onChange={(name) => {
            if (!name || name === selected) return;
            if (Object.keys(node.inputs ?? {}).length) setChoice(name);
            else apply(name);
          }}
        />
      </label>
      <FieldDiagnostics id={templateErrorId} violations={templateErrors} />
      {children.pending ? (
        <p className="text-xs text-muted-foreground">{t('childLoading')}</p>
      ) : null}
      {children.error ? (
        <p role="alert" className="text-xs text-danger">
          {t('childCatalogError')}
        </p>
      ) : null}
      {selected && !child && !children.pending ? (
        <p role="alert" className="text-xs text-danger">
          {t('childUnavailable')}
        </p>
      ) : null}
      {child ? (
        <>
          <ChildSummary
            child={child}
            current={current}
            pending={children.pending}
            error={children.error}
          />
          <ChildInputPanel
            node={node}
            child={child}
            unknownInputs={unknownInputs}
            context={{
              body,
              nodeId: node.id,
              childName: child.name,
              catalog,
              formFields,
              lateFormSchemas,
              fieldViolations,
            }}
            onUpdate={onUpdate}
            registerInvalidDraft={registerInvalidDraft}
          />
        </>
      ) : null}
      <FieldDiagnostics
        id={fieldErrorId(node.id, 'inputs')}
        violations={fieldViolations.get('inputs') ?? []}
      />
      {unmatched.map(([path, violations]) => (
        <FieldDiagnostics key={path} id={fieldErrorId(node.id, path)} violations={violations} />
      ))}
      <Dialog
        open={choice !== null}
        onOpenChange={(open) => {
          if (!open) setChoice(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('childConfirmTitle')}</DialogTitle>
            <DialogDescription>{t('childConfirmDescription')}</DialogDescription>
          </DialogHeader>
          <div className="flex flex-wrap gap-2">
            <Button
              type="button"
              variant="outline"
              onClick={() => {
                setChoice(null);
              }}
            >
              {t('childCancel')}
            </Button>
            <Button
              type="button"
              onClick={() => {
                if (choice !== null) apply(choice);
              }}
            >
              {t('childConfirm')}
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}

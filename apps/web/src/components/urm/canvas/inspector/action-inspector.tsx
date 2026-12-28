import { useMemo, useState } from 'react';
import { ChevronDown, ChevronUp, Plus, Search } from 'lucide-react';
import type { ActionDefinition, ProcessBody, ProcessNode, Violation } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { SourceDialog } from '@/components/urm/source-dialog';
import { SchemaForm, type SchemaFieldDecoration } from '@/components/forms/schema-form';
import { ProcessAccessInput } from '@/components/urm/process-access-input';
import {
  fieldValue,
  isObject,
  normalizedSchema,
  schemaObject,
  supportsSchema,
} from '@/components/forms/schema-model';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { onFailLabel, sourceTypeLabel } from '@/lib/vocabulary';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { BindingField } from './binding-field';
import { NodeEntryBindingField } from './node-entry-binding-field';
import { useAuthoringValidity } from './save-guard';
import { buildReferences, nodeReadScope } from './references';
import { useChildCatalog } from './child-catalog';
import {
  actionDefaults,
  actionInputsProjection,
  hasProcessNoticePolicy,
  RESERVED_SOURCE_INPUT,
} from './action-inputs';
import { FieldDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import { fieldPathKey } from '../model/diagnostics';
import type { ActionCatalog, RunFormField, UpdateNode } from './types';

function ActionInputField({
  body,
  nodeId,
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
}: Readonly<
  SchemaFieldDecoration & {
    body: ProcessBody;
    nodeId: string;
    catalog: ActionCatalog;
    formFields: readonly RunFormField[];
    lateFormSchemas: ReadonlyMap<string, unknown> | undefined;
    fieldViolations: ReadonlyMap<string, readonly Violation[]>;
  }
>) {
  const fieldPath = fieldPathKey(['inputs', ...path]);
  const action = body.nodes.find((node) => node.id === nodeId)?.action;
  const definition = catalog.options?.find((item) => item.name === action);
  return (
    <div data-action-input={fieldPath}>
      <NodeEntryBindingField
        body={body}
        nodeId={nodeId}
        catalog={catalog}
        formFields={formFields}
        lateFormSchemas={lateFormSchemas}
        fieldViolations={fieldViolations}
        contextKey={JSON.stringify([
          nodeId,
          action,
          definition?.package,
          definition?.content_digest,
          path,
        ])}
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

const ON_FAIL = ['rollback', 'pause', 'continue', 'fail'] as const;

function ActionSourceField({
  nodeId,
  inputs,
  projection,
  references,
  errors,
  onUpdate,
}: Readonly<{
  nodeId: string;
  inputs: Record<string, unknown>;
  projection: ReturnType<typeof actionInputsProjection>;
  references: ReturnType<typeof buildReferences>;
  errors: readonly Violation[];
  onUpdate: UpdateNode;
}>) {
  const t = useText();
  const [createSourceOpen, setCreateSourceOpen] = useState(false);
  if (!projection.sourceAuthoring) return null;
  const value = inputs[RESERVED_SOURCE_INPUT];
  const errorId = fieldErrorId(nodeId, fieldPathKey(['inputs', RESERVED_SOURCE_INPUT]));
  const description = ['inspector-source-hint', ...(errors.length > 0 ? [errorId] : [])].join(' ');
  const unsupported = value !== undefined && typeof value !== 'string';
  return (
    <div className="space-y-1">
      <span className="text-xs text-foreground">
        {t('inspectorSource')}
        {projection.sourceRequired ? ' *' : ''}
      </span>
      <div className="flex items-center gap-1.5">
        <div className="min-w-0 flex-1">
          <BindingField
            label={t('inspectorSource')}
            value={typeof value === 'string' ? value : ''}
            references={references}
            describedBy={description}
            invalid={unsupported || errors.length > 0}
            onChange={(next) => {
              const nextInputs =
                next === ''
                  ? Object.fromEntries(
                      Object.entries(inputs).filter(([key]) => key !== RESERVED_SOURCE_INPUT),
                    )
                  : { ...inputs, [RESERVED_SOURCE_INPUT]: next };
              onUpdate({ inputs: nextInputs }, `node:${nodeId}:inputs.${RESERVED_SOURCE_INPUT}`);
            }}
          />
        </div>
        <Button
          type="button"
          variant="outline"
          size="icon"
          className="size-9 shrink-0"
          title={t('sourceCreateInlineAction')}
          aria-label={t('sourceCreateInlineAction')}
          onClick={() => {
            setCreateSourceOpen(true);
          }}
        >
          <Plus className="size-4" />
        </Button>
      </div>
      {createSourceOpen ? (
        <SourceDialog open={createSourceOpen} onOpenChange={setCreateSourceOpen} source={null} />
      ) : null}
      {unsupported ? (
        <p role="alert" className="text-xs text-danger">
          {t('inspectorBindingLiteralInvalid')}
        </p>
      ) : null}
      <span id="inspector-source-hint" className="block text-xs text-muted-foreground">
        {t('inspectorSourceHint')}
      </span>
      <FieldDiagnostics id={errorId} violations={errors} />
    </div>
  );
}

/** Provider label for grouping: the plugin package, falling back to the kind. */
function providerOf(item: ActionDefinition): string {
  if (item.package) return item.package;
  return item.provider_kinds[0] ?? '—';
}

/**
 * The first top-level key whose value differs, so SchemaForm's whole-object
 * change still yields one coalesce key per edited field (one undo step per
 * field, not one per keystroke).
 */
function changedInputKey(previous: Record<string, unknown>, next: Record<string, unknown>): string {
  for (const key of new Set([...Object.keys(previous), ...Object.keys(next)])) {
    if (JSON.stringify(previous[key]) !== JSON.stringify(next[key])) return key;
  }
  return '*';
}

/** Unknown keys and container-level failures still need a visible fallback diagnostic. */
function hasInputControl(schema: unknown, field: string): boolean {
  const root = schemaObject(schema);
  if (!root || !supportsSchema(root) || !field.startsWith('inputs/')) return false;
  const keys = field
    .slice('inputs/'.length)
    .split('/')
    .map((key) => key.replaceAll('~1', '/').replaceAll('~0', '~'));
  let current = root;
  for (const key of keys) {
    const object = normalizedSchema(current, root);
    if (object?.type !== 'object') return false;
    const child = schemaObject(fieldValue(object.properties, key));
    if (!child) return false;
    current = child;
  }
  const leaf = normalizedSchema(current, root);
  return leaf !== null && leaf.type !== 'object';
}

function withoutNoticePolicy(item: ActionDefinition | undefined): ActionDefinition | undefined {
  if (!item || !hasProcessNoticePolicy(item.name)) return item;
  const schema = item.inputs_schema;
  if (!isObject(schema) || !isObject(schema.properties)) return item;
  return {
    ...item,
    inputs_schema: {
      ...schema,
      ...(Array.isArray(schema.required)
        ? { required: schema.required.filter((key: unknown) => key !== 'notice_policy') }
        : {}),
      properties: Object.fromEntries(
        Object.entries(schema.properties).filter(([key]) => key !== 'notice_policy'),
      ),
    },
  };
}

function authoringSchema(projection: ReturnType<typeof actionInputsProjection>) {
  const schema = projection.schema;
  if (!schema || !projection.sourceAuthoring || !isObject(schema.properties)) return schema;
  return {
    ...schema,
    properties: Object.fromEntries(
      Object.entries(schema.properties).filter(([key]) => key !== RESERVED_SOURCE_INPUT),
    ),
  };
}

function ActionPicker({
  node,
  catalog,
  onSelect,
}: Readonly<{
  node: ProcessNode;
  catalog: ActionCatalog;
  onSelect: (item: ActionDefinition) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const [query, setQuery] = useState('');
  const groups = useMemo(() => {
    const options = catalog.options ?? [];
    const needle = query.trim().toLowerCase();
    const filtered = needle
      ? options.filter(
          (item) =>
            item.name.toLowerCase().includes(needle) ||
            item.package.toLowerCase().includes(needle) ||
            (item.description ?? '').toLowerCase().includes(needle),
        )
      : options;
    const byProvider = new Map<string, ActionDefinition[]>();
    for (const item of filtered) {
      const provider = providerOf(item);
      const list = byProvider.get(provider);
      if (list) list.push(item);
      else byProvider.set(provider, [item]);
    }
    return [...byProvider.entries()];
  }, [catalog.options, query]);

  return (
    <div className="space-y-2">
      <div className="relative">
        <Search
          className="pointer-events-none absolute left-2 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground"
          aria-hidden="true"
        />
        <Input
          aria-label={t('inspectorActionSearch')}
          value={query}
          className="pl-7"
          onChange={(event) => {
            setQuery(event.target.value);
          }}
        />
      </div>
      {groups.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t('inspectorActionNone')}</p>
      ) : (
        groups.map(([provider, items]) => {
          const firstKind = items[0]?.provider_kinds[0];
          const groupLabel = firstKind ? sourceTypeLabel(firstKind, language) : provider;
          return (
            <fieldset key={provider} aria-label={provider} className="min-w-0 space-y-0.5">
              <p className="text-xs font-medium text-muted-foreground">{groupLabel}</p>
              {items.map((item) => (
                <Button
                  key={`${item.package}:${item.name}`}
                  type="button"
                  size="sm"
                  variant={item.name === node.action ? 'secondary' : 'ghost'}
                  className="h-auto w-full justify-start whitespace-normal break-words py-1 text-left font-mono text-xs"
                  onClick={() => {
                    onSelect(item);
                  }}
                >
                  {item.name}
                </Button>
              ))}
            </fieldset>
          );
        })
      )}
    </div>
  );
}

export function ActionInspector({
  node,
  index,
  body,
  catalog,
  secretNames,
  formFields,
  lateFormSchemas,
  fieldViolations,
  onUpdate,
}: Readonly<{
  node: ProcessNode;
  index: number;
  body: ProcessBody;
  catalog: ActionCatalog;
  secretNames: readonly string[];
  formFields: readonly RunFormField[];
  lateFormSchemas?: ReadonlyMap<string, unknown> | undefined;
  fieldViolations: ReadonlyMap<string, readonly Violation[]>;
  onUpdate: UpdateNode;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const { outputSchemas } = useChildCatalog();
  const { registerInvalidDraft } = useAuthoringValidity();
  const action = catalog.options?.find((item) => item.name === node.action);
  const projection = actionInputsProjection(withoutNoticePolicy(action));
  const inputs = isObject(node.inputs) ? node.inputs : {};
  const processNotices = hasProcessNoticePolicy(node.action);
  const schemaInputs = processNotices
    ? Object.fromEntries(Object.entries(inputs).filter(([key]) => key !== 'notice_policy'))
    : inputs;
  const [changing, setChanging] = useState(false);

  const references = buildReferences({
    ...nodeReadScope(body, node.id, 'NODE_ENTRY'),
    catalog: catalog.options,
    formFields,
    lateFormSchemas,
    childOutputSchemas: outputSchemas,
    destination: {
      schema: fieldValue(projection.schema?.properties, RESERVED_SOURCE_INPUT),
      root: projection.schema,
    },
  });

  const pickCatalog = catalog.options === undefined && !catalog.error;
  // The current action is the default view: the catalog picker is a deliberate
  // second step, so a long technical catalogue never buries the parameters.
  const showPicker = node.action === undefined || changing || pickCatalog;

  const selectAction = (item: ActionDefinition) => {
    const defaults = actionDefaults(withoutNoticePolicy(item), inputs);
    onUpdate({ action: item.name, inputs: defaults }, `node:${node.id}:action`);
    setChanging(false);
  };

  let schemaPanel = null;
  if (node.action) {
    if (projection.schema) {
      schemaPanel = (
        <SchemaForm
          schema={authoringSchema(projection)}
          value={schemaInputs}
          onChange={(next) => {
            const key = changedInputKey(schemaInputs, next);
            const combined = processNotices
              ? { ...next, notice_policy: inputs.notice_policy }
              : next;
            onUpdate({ inputs: combined }, `node:${node.id}:inputs.${key}`);
          }}
          attempted={false}
          registerInvalidDraft={registerInvalidDraft}
          secretNames={[...secretNames]}
          fieldDecoration={{
            component: ActionInputField,
            props: { body, nodeId: node.id, catalog, formFields, lateFormSchemas, fieldViolations },
          }}
          fieldAttributes={(path) => {
            const key = fieldPathKey(['inputs', ...path]);
            return (fieldViolations.get(key)?.length ?? 0) > 0
              ? { 'aria-invalid': true, 'aria-describedby': fieldErrorId(node.id, key) }
              : {};
          }}
        />
      );
    } else {
      schemaPanel = (
        <p role="alert" className="text-xs text-danger">
          {t('inspectorInputSchemaUnavailable')}
        </p>
      );
    }
  }

  const inputErrors = [...fieldViolations.entries()].filter(
    ([field]) => field === 'inputs' || field.startsWith('inputs/'),
  );

  const attempts = node.retry?.attempts ?? 1;
  const backoff = node.retry?.backoff ?? '';

  return (
    <div className="space-y-3">
      <div className="space-y-1">
        <span className="text-xs text-foreground">{t('inspectorAction')}</span>
        {node.action ? (
          <p className="font-mono text-xs text-muted-foreground">{node.action}</p>
        ) : (
          <p className="text-xs text-muted-foreground">{t('inspectorActionNone')}</p>
        )}
        <ActionCatalogPanel
          node={node}
          catalog={catalog}
          showPicker={showPicker}
          changing={changing}
          onChanging={setChanging}
          onSelect={selectAction}
        />
      </div>
      {schemaPanel}
      {node.action === 'access.renew' && inputs.notice_policy === 'retain' ? (
        <p className="text-xs text-muted-foreground">
          {language === 'ru'
            ? 'Сохранить текущие настройки уведомлений'
            : 'Keep current notification settings'}
        </p>
      ) : processNotices ? (
        <ProcessAccessInput
          key={`${node.id}:${node.action ?? ''}`}
          value={inputs.notice_policy}
          onChange={(notice_policy) => {
            onUpdate(
              { inputs: { ...inputs, notice_policy } },
              `node:${node.id}:inputs.notice_policy`,
            );
          }}
        />
      ) : null}
      <ActionSourceField
        nodeId={node.id}
        inputs={inputs}
        projection={projection}
        references={references}
        errors={fieldViolations.get(fieldPathKey(['inputs', RESERVED_SOURCE_INPUT])) ?? []}
        onUpdate={onUpdate}
      />
      {inputErrors
        .filter(
          ([field]) =>
            !(
              projection.sourceAuthoring &&
              field === fieldPathKey(['inputs', RESERVED_SOURCE_INPUT])
            ) && !hasInputControl(authoringSchema(projection), field),
        )
        .map(([field, violations]) => (
          <div key={field}>
            <p className="text-xs text-muted-foreground">{field.replace(/^inputs\//, '')}</p>
            <FieldDiagnostics
              id={fieldErrorId(`${node.id}-${String(index)}`, field)}
              violations={violations}
            />
          </div>
        ))}
      {/* Failure handling is deliberate and rare: kept out of the parameter path. */}
      <details className="space-y-3 border-t border-border pt-3">
        <summary className="cursor-pointer text-xs text-foreground">
          {t('inspectorAdvanced')}
        </summary>
        <label className="block space-y-1">
          <span className="text-xs text-foreground">{t('inspectorOnFail')}</span>
          <Select
            value={node.on_fail ?? 'fail'}
            onValueChange={(policy) => {
              const match = ON_FAIL.find((value) => value === policy);
              if (match) {
                onUpdate({ on_fail: match }, `node:${node.id}:on_fail`);
              }
            }}
          >
            <SelectTrigger aria-label={t('inspectorOnFail')}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {ON_FAIL.map((policy) => (
                <SelectItem key={policy} value={policy}>
                  {onFailLabel(policy, language)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </label>
        <div className="grid grid-cols-2 gap-2">
          <label className="block space-y-1">
            <span className="text-xs text-foreground">{t('inspectorRetryAttempts')}</span>
            <Input
              type="number"
              min={1}
              step={1}
              aria-label={t('inspectorRetryAttempts')}
              value={attempts}
              onChange={(event) => {
                const next = Number(event.target.value);
                if (!Number.isInteger(next) || next < 1) return;
                onUpdate({ retry: { attempts: next, backoff } }, `node:${node.id}:retry.attempts`);
              }}
            />
          </label>
          <label className="block space-y-1">
            <span className="text-xs text-foreground">{t('inspectorRetryBackoff')}</span>
            <Input
              aria-label={t('inspectorRetryBackoff')}
              value={backoff}
              onChange={(event) => {
                onUpdate(
                  { retry: { attempts, backoff: event.target.value } },
                  `node:${node.id}:retry.backoff`,
                );
              }}
            />
          </label>
        </div>
      </details>
    </div>
  );
}

function ActionCatalogPanel({
  node,
  catalog,
  showPicker,
  changing,
  onChanging,
  onSelect,
}: Readonly<{
  node: ProcessNode;
  catalog: ActionCatalog;
  showPicker: boolean;
  changing: boolean;
  onChanging: (changing: boolean) => void;
  onSelect: (item: ActionDefinition) => void;
}>) {
  const t = useText();
  if (!showPicker) {
    if (!node.action) return null;
    return (
      <Button
        type="button"
        size="sm"
        variant="outline"
        onClick={() => {
          onChanging(true);
        }}
      >
        <ChevronDown className="size-3.5" aria-hidden="true" />
        {t('inspectorActionChange')}
      </Button>
    );
  }
  if (catalog.error)
    return (
      <p role="alert" className="text-xs text-danger">
        {t('inspectorCatalogUnavailable')}
      </p>
    );
  if (catalog.pending || !catalog.options)
    return (
      <output className="block text-xs text-muted-foreground">
        {t('inspectorCatalogLoading')}
      </output>
    );
  return (
    <>
      {changing && node.action ? (
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className="justify-start"
          onClick={() => {
            onChanging(false);
          }}
        >
          <ChevronUp className="size-3.5" aria-hidden="true" />
          {t('inspectorActionKeep')}
        </Button>
      ) : null}
      <ActionPicker node={node} catalog={catalog} onSelect={onSelect} />
    </>
  );
}

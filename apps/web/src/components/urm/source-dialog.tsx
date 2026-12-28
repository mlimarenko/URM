import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import { Plus } from 'lucide-react';
import { toast } from 'sonner';
import { api, type Provider, type Source } from '@/api';
import { createSaveStore, useSaveFeedback, valueAtPath } from './use-save-feedback';
import { Disclosure, FormActions } from '@/components/urm/primitives';
import { ErrorState } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { sourceTypeHint, sourceTypeLabel } from '@/lib/vocabulary';
import { SchemaForm } from '@/components/forms/schema-form';
import {
  isObject,
  fieldValue,
  formState,
  normalizedSchema,
  schemaObject,
  withDefaults,
  supportsSchema,
  requiredFieldNames,
  requiredFieldsPresent,
  type JsonObject,
} from '@/components/forms/schema-model';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Checkbox } from '@/components/ui/checkbox';
import { ServiceIcon } from './service-icon';

const sourceSaves = createSaveStore<{
  name: string;
  kind: string;
  config: JsonObject;
  requiresApproval: boolean;
  choosingType: boolean;
}>();

function useOptionalSession() {
  try {
    return useSession();
  } catch {
    return { me: null, can: () => true };
  }
}

function useOptionalQueryClient() {
  try {
    return useQueryClient();
  } catch {
    return null;
  }
}

function SourceTypeChooser({
  errorId,
  providers,
  selectedKind,
  schema,
  open,
  onOpenChange,
  onSelect,
}: Readonly<{
  errorId: string | undefined;
  providers: readonly Provider[];
  selectedKind: string | undefined;
  schema: Provider['config_schema'] | undefined;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSelect: (provider: Provider) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const typeGroup = useId();
  const summary = useRef<HTMLElement>(null);
  function closeChoices() {
    onOpenChange(false);
    summary.current?.focus();
  }
  return (
    <details
      open={open}
      onToggle={(event) => {
        onOpenChange(event.currentTarget.open);
      }}
      className="min-w-0 rounded-md border border-border p-3"
    >
      <summary
        ref={summary}
        aria-invalid={Boolean(errorId)}
        aria-describedby={errorId}
        className="flex min-h-9 cursor-pointer list-none items-center justify-between gap-2 rounded-sm text-sm font-medium focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
      >
        <span className="flex min-w-0 items-center gap-2">
          {selectedKind ? (
            <>
              <span className="grid size-7 shrink-0 place-items-center rounded-md border border-border bg-background p-1">
                <ServiceIcon kind={selectedKind} className="size-full" />
              </span>
              <span className="min-w-0 [overflow-wrap:anywhere]">
                {sourceTypeLabel(selectedKind, language, schema?.title)}
              </span>
            </>
          ) : (
            <span className="text-muted-foreground">{t('sourceTypeLabel')}</span>
          )}
        </span>
        <span className="shrink-0 text-xs text-muted-foreground">
          {t('sourceChangeTypeAction')}
        </span>
      </summary>
      <fieldset className="mt-2 min-w-0">
        <legend className="sr-only">{t('sourceTypeLabel')}</legend>
        <div className="grid gap-2 sm:grid-cols-2">
          {providers.map((item, index) => {
            const id = `${typeGroup}-${index.toString()}`;
            const title = sourceTypeLabel(item.kind, language, item.config_schema.title);
            return (
              <label
                key={item.kind}
                htmlFor={id}
                aria-label={title}
                className="relative min-w-0 cursor-pointer"
              >
                <input
                  id={id}
                  type="radio"
                  name={typeGroup}
                  value={item.kind}
                  checked={selectedKind === item.kind}
                  aria-describedby={`${id}-hint`}
                  onChange={() => {
                    onSelect(item);
                    closeChoices();
                  }}
                  onClick={() => {
                    if (selectedKind === item.kind) closeChoices();
                  }}
                  className="peer absolute right-3 top-3 z-10 size-4 accent-primary"
                />
                <span className="flex h-full min-w-0 items-start gap-3 rounded-lg border border-border p-3 peer-checked:border-primary peer-checked:bg-accent peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-ring">
                  <span className="grid size-9 shrink-0 place-items-center rounded-md border border-border bg-background p-1.5">
                    <ServiceIcon kind={item.kind} className="size-full" />
                  </span>
                  <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="pr-5 text-sm font-medium leading-snug [overflow-wrap:anywhere]">
                      {title}
                    </span>
                    <span
                      id={`${id}-hint`}
                      className="text-xs leading-snug text-muted-foreground [overflow-wrap:anywhere]"
                    >
                      {sourceTypeHint(item.kind, language, item.config_schema.description)}
                    </span>
                  </span>
                </span>
              </label>
            );
          })}
        </div>
      </fieldset>
    </details>
  );
}

// SchemaForm handles absent values, but a cleared text control emits an empty string.
function clearedRequiredPaths(schema: unknown, config: JsonObject) {
  const root = schemaObject(schema) ?? {};
  const paths = new Set<string>();

  function visit(raw: JsonObject, data: JsonObject, path: string[]) {
    const node = normalizedSchema(raw, root);
    if (node?.type !== 'object') return;
    const { values, visible } = formState(node, data);
    for (const key of requiredFieldNames(node, values)) {
      if (!visible.has(key)) continue;
      const child = schemaObject(fieldValue(node.properties, key));
      if (!child) continue;
      const value = fieldValue(values, key);
      const next = [...path, key];
      if (value === '') paths.add(JSON.stringify(next));
      else if (isObject(value)) visit(child, value, next);
    }
  }

  visit(root, config, []);
  return paths;
}

function SourceSchemaFields({
  providers,
  selectedKind,
  schema,
  config,
  onConfigChange,
  secretNames,
  attempted,
  configError,
}: Readonly<{
  configError: { id: string; path: string[] } | undefined;
  providers: UseQueryResult<Provider[]>;
  selectedKind: string | undefined;
  schema: Provider['config_schema'] | undefined;
  config: JsonObject;
  onConfigChange: (config: JsonObject) => void;
  secretNames: string[];
  attempted: boolean;
}>) {
  const t = useText();
  const requiredHint = useId();
  if (providers.isPending) return <output className="block">{t('sourceReadingSchema')}</output>;
  if (providers.error)
    return <ErrorState error={providers.error} onRetry={providers.refetch} compact />;
  if (!providers.data.length && !selectedKind)
    return (
      <p role="alert" className="text-sm text-muted-foreground">
        {t('sourceNoModules')}
      </p>
    );
  if (!selectedKind) return null;
  if (!schema)
    return (
      <p role="alert" className="text-danger">
        {t('sourceNoSchema')}
      </p>
    );
  const cleared = attempted ? clearedRequiredPaths(schema, config) : new Set<string>();
  return (
    <>
      {cleared.size > 0 ? (
        <span id={requiredHint} className="sr-only">{t('schemaRequired')}</span>
      ) : null}
      <SchemaForm
        schema={schema}
        value={config}
        onChange={onConfigChange}
        secretNames={secretNames}
        attempted={attempted}
        fieldAttributes={(path) => {
          const rejection =
            configError?.path.length === path.length &&
            path.every((part, index) => part === configError?.path[index])
              ? configError?.id
              : undefined;
          const required = cleared.has(JSON.stringify(path)) ? requiredHint : undefined;
          const description = [required, rejection].filter(Boolean).join(' ');
          return description ? { 'aria-invalid': true, 'aria-describedby': description } : {};
        }}
      />
    </>
  );
}

function SourceConnectionFields({
  canManageSecrets,
  ...fields
}: Readonly<Parameters<typeof SourceSchemaFields>[0] & { canManageSecrets: boolean }>) {
  const t = useText();
  const configured = Boolean(fields.selectedKind && fields.schema);
  const activeDirectory = fields.config.dialect === 'active_directory';
  const metricTitles = activeDirectory
    ? Object.values(fields.schema?.['x-urm-report-metrics'] ?? {})
        .map((metric) => metric.title)
        .filter((title): title is string => Boolean(title))
    : [];
  return (
    <div className="flex min-w-0 flex-col gap-3">
      {configured ? (
        <h3 className="text-sm font-semibold">{t('sourceConnectionParameters')}</h3>
      ) : null}
      <SourceSchemaFields {...fields} />
      {configured && metricTitles.length ? (
        <p className="text-xs leading-relaxed text-muted-foreground">
          {t('sourceReportMetrics', { metrics: metricTitles.join(', ') })}
        </p>
      ) : null}
      {configured ? (
        <p className="text-xs leading-relaxed text-muted-foreground">
          {t('sourceCredentialsHint')}{' '}
          {canManageSecrets ? (
            <a
              href="/secrets"
              target="_blank"
              rel="noopener noreferrer"
              className="rounded-sm text-primary underline underline-offset-4 focus-visible:outline-2 focus-visible:outline-ring"
            >
              {t('sourceOpenSecrets')}
            </a>
          ) : null}
        </p>
      ) : null}
    </div>
  );
}

function SourceAdvancedSettings({
  provider,
  selectedKind,
  requiresApproval,
  onApprovalChange,
}: Readonly<{
  provider: Provider | undefined;
  selectedKind: string | undefined;
  requiresApproval: boolean;
  onApprovalChange: (requiresApproval: boolean) => void;
}>) {
  const t = useText();
  const approvalHint = useId();
  if (!selectedKind) return null;
  return (
    <Disclosure title={t('sourceAdvanced')}>
      <label className="flex min-w-0 cursor-pointer items-start gap-2">
        <Checkbox
          checked={requiresApproval}
          onCheckedChange={(checked) => {
            onApprovalChange(checked === true);
          }}
          className="mt-0.5"
          aria-describedby={approvalHint}
        />
        <span className="text-sm text-foreground">
          {t('sourceRequiresApproval')}
          <span id={approvalHint} className="mt-0.5 block text-xs text-muted-foreground">
            {t('sourceRequiresApprovalHint')}
          </span>
        </span>
      </label>
      <dl className="mt-4 grid min-w-0 gap-1 text-xs text-muted-foreground">
        <dt>{t('sourceModule')}</dt>
        <dd className="font-mono [overflow-wrap:anywhere]">
          {selectedKind}
          {provider ? ` · ${provider.package}` : ''}
        </dd>
      </dl>
    </Disclosure>
  );
}

/** Inline "create source" button with its dialog; callers gate the permission. */
export function SourceCreateButton() {
  const t = useText();
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button
        type="button"
        variant="outline"
        size="icon"
        className="size-9 shrink-0"
        title={t('sourceCreateInlineAction')}
        aria-label={t('sourceCreateInlineAction')}
        onClick={() => {
          setOpen(true);
        }}
      >
        <Plus className="size-4" />
      </Button>
      {open ? <SourceDialog open={open} onOpenChange={setOpen} source={null} /> : null}
    </>
  );
}

export function SourceDialog({
  open,
  onOpenChange,
  source,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  source: Source | null;
}>) {
  const { me } = useOptionalSession();
  if (!open) return null;
  const editorKey = JSON.stringify([me?.subject, source ? 'edit' : 'create', source?.id, source?.name]);
  return (
    <SourceEditor
      key={editorKey}
      editorKey={editorKey}
      source={source}
      onOpenChange={onOpenChange}
    />
  );
}

function SourceEditor({
  editorKey,
  onOpenChange,
  source,
}: Readonly<{
  editorKey: string;
  onOpenChange: (open: boolean) => void;
  source: Source | null;
}>) {
  const queryClient = useOptionalQueryClient();
  const t = useText();
  const nameHint = useId();
  const providers = useQuery({
    queryKey: ['providers'],
    queryFn: api.listProviders,
  });
  const feedback = useSaveFeedback(sourceSaves, {
    editorKey,
    operation: source ? 'updateSource' : 'createSource',
    waitingForFields: providers.isPending,
    onClose: () => {
      onOpenChange(false);
    },
    request: (input) => {
      const settings = {
        kind: input.kind,
        config: input.config,
        requires_person_approval: input.requiresApproval,
      };
      return source
        ? api.updateSource(source.name, settings)
        : api.createSource({ name: input.name.trim(), ...settings });
    },
    onSaved: () => {
      toast.success(source ? t('sourceUpdated') : t('sourceAdded'));
      void queryClient?.invalidateQueries({ queryKey: ['sources'] });
    },
  });
  const { busy, draft, attempt, failure } = feedback;
  const [choosingType, setChoosingType] = useState(draft?.choosingType ?? !source);
  const [name, setName] = useState(draft?.name ?? source?.name ?? '');
  const [kind, setKind] = useState(draft?.kind ?? source?.kind ?? '');
  const [config, setConfig] = useState<JsonObject>(
    draft?.config ?? (isObject(source?.config) ? source.config : {}),
  );
  const [requiresApproval, setRequiresApproval] = useState(
    draft?.requiresApproval ?? source?.requires_person_approval ?? false,
  );
  const { can } = useOptionalSession();
  const secrets = useQuery({
    queryKey: ['secrets'],
    queryFn: api.listSecrets,
    enabled: can('secrets.manage'),
  });

  const selectedKind = kind || source?.kind;
  const provider = providers.data?.find((p) => p.kind === selectedKind);
  const schema = provider?.config_schema;

  const currentDraft = { name, kind, config, requiresApproval, choosingType };
  const attempted = attempt > 0;
  const nameError = attempted && !name.trim() ? t('sourceNameRequired')
    : failure?.target === 'name' ? t(failure.message) : null;
  const kindError = attempted && !kind ? t('sourceKindRequired')
    : failure?.target === 'kind' ? t(failure.message) : null;
  const configPath = failure?.target === 'config' ? failure.path : undefined;
  const missing = schema && supportsSchema(schema) && !requiredFieldsPresent(schema, config);
  const configError = failure?.target === 'config' ? t(failure.message) : null;

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) feedback.dismiss(currentDraft);
      }}
    >
      <DialogContent
        onOpenAutoFocus={feedback.onOpenAutoFocus}
        className="max-h-[90vh] max-w-2xl overflow-y-auto scrollbar-thin"
      >
        <DialogHeader>
          <DialogTitle className="text-foreground">
            {source ? t('sourceDialogEdit', { name: source.name }) : t('sourceDialogNew')}
          </DialogTitle>
        </DialogHeader>

        <div ref={feedback.region} className="grid min-w-0 gap-4">
        <div className="grid items-start gap-3 sm:grid-cols-2">
          <div className={choosingType ? 'min-w-0 sm:col-span-2' : 'min-w-0'}>
            {choosingType && !selectedKind ? null : (
              <span className="mb-1 block text-xs font-medium text-foreground">
                {t('sourceTypeLabel')}
              </span>
            )}
            <div inert={busy}>
              <SourceTypeChooser
                errorId={kindError ? `${nameHint}-kind-error` : undefined}
                providers={providers.data ?? []}
                selectedKind={selectedKind}
                schema={schema}
                open={choosingType}
                onOpenChange={setChoosingType}
                onSelect={(item) => {
                  if (busy) return;
                  feedback.clear('kind');
                  feedback.clear('config');
                  setKind(item.kind);
                  setConfig(withDefaults(item.config_schema, {}));
                }}
              />
            </div>
            {kindError ? (
              <p key={attempt} id={`${nameHint}-kind-error`} role="alert" className="mt-1 text-sm text-danger">
                {kindError}
              </p>
            ) : null}
          </div>

          <label className={choosingType ? 'block min-w-0 sm:col-span-2' : 'block min-w-0'}>
            <span className="text-xs font-medium text-foreground">{t('sourceNameLabel')} *</span>
            <Input
              value={source ? source.name : name}
              aria-label={t('sourceNameLabel')}
              maxLength={255}
              disabled={busy || Boolean(source)}
              aria-required="true"
              aria-invalid={Boolean(nameError)}
              aria-describedby={nameError ? `${nameHint} ${nameHint}-error` : nameHint}
              onChange={(e) => {
                if (e.target.value.trim() !== name.trim()) feedback.clear('name');
                else feedback.markEdited();
                setName(e.target.value);
              }}
              className="mt-1 w-full text-sm disabled:opacity-60"
            />
            <span
              id={nameHint}
              className="mt-1 block text-xs leading-snug text-muted-foreground"
            >
              {t(source ? 'sourceNameFixedHint' : 'sourceNameHint')}
            </span>
            {nameError ? (
              <span key={attempt} id={`${nameHint}-error`} role="alert" className="mt-1 block text-sm text-danger">
                {nameError}
              </span>
            ) : null}
          </label>
        </div>

        {attempted && missing ? (
          <p
            key={`required-${String(attempt)}`}
            id={`${nameHint}-config-required`}
            role="alert"
            data-save-error
            tabIndex={-1}
            className="rounded-sm text-sm text-danger focus-visible:outline-2 focus-visible:outline-ring"
          >
            {t('sourceParametersRequired')}
          </p>
        ) : null}
        {configError ? (
          <p
            key={`config-${String(attempt)}`}
            id={`${nameHint}-config-error`}
            role="alert"
            data-save-error
            tabIndex={-1}
            className="rounded-sm text-sm text-danger focus-visible:outline-2 focus-visible:outline-ring"
          >
            {configError}
          </p>
        ) : null}
        <div inert={busy} className="grid min-w-0 gap-4">
          <SourceConnectionFields
            providers={providers}
            selectedKind={selectedKind}
            schema={schema}
            config={config}
            configError={configPath ? { id: `${nameHint}-config-error`, path: configPath } : undefined}
            onConfigChange={(next) => {
              if (busy) return;
              if (
                configPath &&
                !Object.is(valueAtPath(config, configPath), valueAtPath(next, configPath))
              ) {
                feedback.clear('config');
              } else {
                feedback.markEdited();
              }
              setConfig(next);
            }}
            secretNames={(secrets.data ?? []).map((secret) => secret.name)}
            attempted={attempted}
            canManageSecrets={can('secrets.manage')}
          />

          <SourceAdvancedSettings
            provider={provider}
            selectedKind={selectedKind}
            requiresApproval={requiresApproval}
            onApprovalChange={(next) => {
              if (busy) return;
              feedback.markEdited();
              setRequiresApproval(next);
            }}
          />
        </div>

        {secrets.error && can('secrets.manage') ? (
          <ErrorState
            error={secrets.error}
            onRetry={() => {
              void secrets.refetch();
            }}
            compact
          />
        ) : null}

        {failure?.target === 'form' ? (
          <p
            key={`save-${String(attempt)}`}
            role="alert"
            data-save-error
            tabIndex={-1}
            className="rounded-sm text-sm text-danger focus-visible:outline-2 focus-visible:outline-ring"
          >
            {t(failure.message)}
          </p>
        ) : null}
        </div>

        <FormActions
          onCancel={feedback.reset}
          disabled={
            busy ||
            providers.isPending ||
            Boolean(providers.error) ||
            !providers.data?.length ||
            Boolean(selectedKind && (!schema || !supportsSchema(schema)))
          }
          submitLabel={t(source ? 'save' : 'sourcesAddAction')}
          onSubmit={() => {
            if (busy) return;
            if (!name.trim() || !kind || !schema || !supportsSchema(schema) || missing) {
              feedback.invalid();
              return;
            }
            feedback.submit(currentDraft);
          }}
        />
      </DialogContent>
    </Dialog>
  );
}

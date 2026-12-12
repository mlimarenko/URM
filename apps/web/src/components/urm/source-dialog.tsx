import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import { Plus } from 'lucide-react';
import { toast } from 'sonner';
import { api, type ApiError, type Provider, type Source } from '@/api';
import { Disclosure, FormActions } from '@/components/urm/primitives';
import { ErrorState } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { sourceTypeHint, sourceTypeLabel } from '@/lib/vocabulary';
import { SchemaForm } from '@/components/forms/schema-form';
import {
  isObject,
  withDefaults,
  supportsSchema,
  requiredFieldsPresent,
  type JsonObject,
} from '@/components/forms/schema-model';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Checkbox } from '@/components/ui/checkbox';

function useOptionalSession() {
  try {
    return useSession();
  } catch {
    return { can: () => true };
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
  providers,
  selectedKind,
  schema,
  open,
  onOpenChange,
  onSelect,
}: Readonly<{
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
        className="flex min-h-9 cursor-pointer list-none items-center justify-between gap-2 rounded-sm text-sm font-medium focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
      >
        <span>
          {selectedKind
            ? sourceTypeLabel(selectedKind, language, schema?.title)
            : t('sourceTypeLabel')}
        </span>
        <span className="text-xs text-muted-foreground">{t('sourceChangeTypeAction')}</span>
      </summary>
      <fieldset className="mt-2 min-w-0">
        <legend className="sr-only">{t('sourceTypeLabel')}</legend>
        <div className="grid gap-2 sm:grid-cols-3">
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
                  className="peer absolute top-3.5 left-3 size-4 accent-primary"
                />
                <span className="flex h-full min-w-0 flex-col gap-1 rounded-md border border-border p-3 pl-9 peer-checked:border-primary peer-checked:bg-accent peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-ring">
                  <span className="text-sm font-medium [overflow-wrap:anywhere]">{title}</span>
                  <span
                    id={`${id}-hint`}
                    className="text-xs leading-relaxed text-muted-foreground [overflow-wrap:anywhere]"
                  >
                    {sourceTypeHint(item.kind, language, item.config_schema.description)}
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

function SourceSchemaFields({
  providers,
  selectedKind,
  schema,
  config,
  onConfigChange,
  secretNames,
  attempted,
}: Readonly<{
  providers: UseQueryResult<Provider[]>;
  selectedKind: string | undefined;
  schema: Provider['config_schema'] | undefined;
  config: JsonObject;
  onConfigChange: (config: JsonObject) => void;
  secretNames: string[];
  attempted: boolean;
}>) {
  const t = useText();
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
  return (
    <SchemaForm
      schema={schema}
      value={config}
      onChange={onConfigChange}
      secretNames={secretNames}
      attempted={attempted}
    />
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
  const queryClient = useOptionalQueryClient();
  const t = useText();
  const nameHint = useId();
  const [choosingType, setChoosingType] = useState(!source);
  const providers = useQuery({
    queryKey: ['providers'],
    queryFn: api.listProviders,
    enabled: open,
  });
  const [name, setName] = useState(source?.name ?? '');
  const [kind, setKind] = useState(source?.kind ?? '');
  const [config, setConfig] = useState<JsonObject>(isObject(source?.config) ? source.config : {});
  const [requiresApproval, setRequiresApproval] = useState(
    source?.requires_person_approval ?? false,
  );
  const [attempted, setAttempted] = useState(false);
  const { can } = useOptionalSession();
  const secrets = useQuery({
    queryKey: ['secrets'],
    queryFn: api.listSecrets,
    enabled: open && can('secrets.manage'),
  });

  const selectedKind = kind || source?.kind;
  const provider = providers.data?.find((p) => p.kind === selectedKind);
  const schema = provider?.config_schema;

  const save = useMutation({
    mutationFn: () => {
      return source
        ? api.updateSource(source.name, {
            kind: kind || source.kind,
            config,
            requires_person_approval: requiresApproval,
          })
        : api.createSource({
            name: name.trim(),
            kind,
            config,
            requires_person_approval: requiresApproval,
          });
    },
    onSuccess: () => {
      toast.success(source ? t('sourceUpdated') : t('sourceAdded'));
      void queryClient?.invalidateQueries({ queryKey: ['sources'] });
      onOpenChange(false);
    },
    onError: (error: ApiError) =>
      toast.error(
        !source && error.status === 409 ? t('sourceNameConflict') : t('sourceSaveFailed'),
      ),
  });

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] max-w-2xl overflow-y-auto scrollbar-thin">
        <DialogHeader>
          <DialogTitle className="text-foreground">
            {source ? t('sourceDialogEdit', { name: source.name }) : t('sourceDialogNew')}
          </DialogTitle>
        </DialogHeader>

        <div className="grid items-start gap-3 sm:grid-cols-2">
          <div className={choosingType ? 'min-w-0 sm:col-span-2' : 'min-w-0'}>
            <span className="mb-1 block text-xs font-medium text-foreground">
              {t('sourceTypeLabel')}
            </span>
            <SourceTypeChooser
              providers={providers.data ?? []}
              selectedKind={selectedKind}
              schema={schema}
              open={choosingType}
              onOpenChange={setChoosingType}
              onSelect={(item) => {
                setKind(item.kind);
                setConfig(withDefaults(item.config_schema, {}));
              }}
            />
          </div>

          <label className={choosingType ? 'block min-w-0 sm:col-span-2' : 'block min-w-0'}>
            <span className="text-xs font-medium text-foreground">{t('sourceNameLabel')} *</span>
            <Input
              value={source ? source.name : name}
              aria-label={t('sourceNameLabel')}
              maxLength={255}
              disabled={Boolean(source)}
              aria-required="true"
              aria-describedby={nameHint}
              onChange={(e) => {
                setName(e.target.value);
              }}
              className="mt-1 w-full text-sm disabled:opacity-60"
            />
            <span
              id={nameHint}
              className="mt-1 block text-[11px] leading-snug text-muted-foreground"
            >
              {t(source ? 'sourceNameFixedHint' : 'sourceNameHint')}
            </span>
          </label>
        </div>

        {attempted && (!name.trim() || !kind) ? (
          <p role="alert" className="text-danger">
            {t('sourceSpecifyNameType')}
          </p>
        ) : null}
        <SourceConnectionFields
          providers={providers}
          selectedKind={selectedKind}
          schema={schema}
          config={config}
          onConfigChange={setConfig}
          secretNames={(secrets.data ?? []).map((secret) => secret.name)}
          attempted={attempted}
          canManageSecrets={can('secrets.manage')}
        />

        <SourceAdvancedSettings
          provider={provider}
          selectedKind={selectedKind}
          requiresApproval={requiresApproval}
          onApprovalChange={setRequiresApproval}
        />

        {secrets.error && can('secrets.manage') ? (
          <ErrorState
            error={secrets.error}
            onRetry={() => {
              void secrets.refetch();
            }}
            compact
          />
        ) : null}

        <FormActions
          onCancel={() => {
            onOpenChange(false);
          }}
          disabled={
            save.isPending ||
            providers.isPending ||
            Boolean(providers.error) ||
            !providers.data?.length ||
            Boolean(selectedKind && (!schema || !supportsSchema(schema)))
          }
          submitLabel={t(source ? 'save' : 'sourcesAddAction')}
          onSubmit={() => {
            setAttempted(true);
            if (
              name.trim() &&
              kind &&
              schema &&
              supportsSchema(schema) &&
              requiredFieldsPresent(schema, config)
            )
              save.mutate();
          }}
        />
      </DialogContent>
    </Dialog>
  );
}

import { createElement, useContext, useState, type ComponentType } from 'react';
import { QueryClientContext, useQuery, type UseQueryResult } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { toast } from 'sonner';
import { api, type LaunchForm } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { ErrorState, SkeletonRows } from '@/components/urm/states';
import { useText } from '@/i18n/messages';
import { useSession } from '@/hooks/use-session';
import { FormEditor } from './form-editor';
import { FormPreview } from './form-preview';
import { InlineCreateDialog } from './schema-form';
import { formQuery } from './form-query';
import {
  FORM_NAME_PATTERN,
  FORM_DRAFT_PROBLEM_MESSAGES,
  formDraftFromSchema,
  formDraftProblem,
  formSchemaFromDraft,
  type FormDraft,
} from './form-editor-model';

type CatalogForm = Extract<LaunchForm, { kind: 'catalog' }>;

interface AccessorySlot<State extends object, Data extends object> {
  component: ComponentType<State & Data>;
  props: Data;
}

/** Slots keep component identity stable while editor state and caller data change. */
function FormAccessory<State extends object, Data extends object>({
  slot,
  state,
}: Readonly<{ slot: AccessorySlot<State, Data> | undefined; state: State }>) {
  return slot ? createElement(slot.component, { ...slot.props, ...state }) : null;
}

function initialDefinitionDraft(value: LaunchForm | undefined, title: string) {
  return formDraftFromSchema(value?.kind === 'inline' ? value.schema : { title });
}

function initialCatalogSelection(value: LaunchForm | undefined): CatalogForm {
  return value?.kind === 'catalog' ? value : { kind: 'catalog', name: '' };
}

function catalogSelectionLoadable(
  canPublish: boolean,
  kind: LaunchForm['kind'],
  catalog: CatalogForm,
): boolean {
  return canPublish && kind === 'catalog' && Boolean(catalog.name);
}

function definitionSelectionReady(
  kind: LaunchForm['kind'],
  inlineValid: boolean,
  selected: { published: boolean } | undefined,
): boolean {
  if (kind === 'inline') return inlineValid;
  return selected?.published === true;
}

function definitionSelection(
  kind: LaunchForm['kind'],
  draft: ReturnType<typeof formDraftFromSchema>,
  catalog: CatalogForm,
  catalogSchema: unknown,
): { schema: unknown; value: LaunchForm } {
  if (kind === 'inline') {
    const schema = formSchemaFromDraft(draft);
    return { schema, value: { kind: 'inline', schema } };
  }
  return { schema: catalogSchema, value: catalog };
}

function CreateFormInlineDialog({
  open,
  onOpenChange,
  onCreated,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated: (formName: string) => void;
}>) {
  const t = useText();
  const queryClient = useContext(QueryClientContext);
  const [name, setName] = useState('');
  const [title, setTitle] = useState('');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleCreate = async (event: { preventDefault: () => void }) => {
    event.preventDefault();
    const trimmedName = name.trim();
    const trimmedTitle = title.trim();
    if (
      !FORM_NAME_PATTERN.test(trimmedName) ||
      trimmedName.length > 80 ||
      !trimmedTitle ||
      trimmedTitle.length > 160
    )
      return;
    setPending(true);
    setError(null);
    try {
      const detail = await api.createForm({
        name: trimmedName,
        schema: {
          type: 'object',
          title: trimmedTitle,
          properties: {},
          required: [],
          additionalProperties: false,
        },
      });
      toast.success(t('formsCreated'));
      void queryClient?.invalidateQueries({ queryKey: ['forms'] });
      onCreated(detail.name);
      setName('');
      setTitle('');
      onOpenChange(false);
    } catch (err: unknown) {
      const status = (err as { status?: number }).status;
      setError(status === 409 ? t('formsNameConflict') : t('formsCreateFailed'));
    } finally {
      setPending(false);
    }
  };

  return (
    <InlineCreateDialog
      open={open}
      onOpenChange={onOpenChange}
      onSubmit={handleCreate}
      title={t('formsNewTitle')}
      description={t('formsNewDescription')}
      error={error}
      pending={pending}
      disabled={!name.trim() || !title.trim()}
    >
      <label className="block space-y-1">
        <span className="text-xs font-medium text-foreground">{t('formsNameLabel')} *</span>
        <Input
          value={name}
          onChange={(e) => {
            setName(e.target.value);
          }}
          placeholder="account-access"
          maxLength={80}
          pattern={FORM_NAME_PATTERN.source}
          autoFocus
          required
        />
      </label>

      <label className="block space-y-1">
        <span className="text-xs font-medium text-foreground">{t('formsTitleLabel')} *</span>
        <Input
          value={title}
          onChange={(e) => {
            setTitle(e.target.value);
          }}
          placeholder="Запрос доступа к аккаунту"
          maxLength={160}
          required
        />
      </label>
    </InlineCreateDialog>
  );
}

function CatalogFormPicker({
  value,
  onChange,
}: Readonly<{ value: CatalogForm; onChange: (value: CatalogForm) => void }>) {
  const t = useText();
  const [offset, setOffset] = useState(0);
  const [createOpen, setCreateOpen] = useState(false);
  const forms = useQuery({
    queryKey: ['forms', { limit: 20, offset }],
    queryFn: () => api.listForms({ limit: 20, offset }),
  });
  return (
    <div className="flex flex-col gap-4">
      {forms.isPending ? <SkeletonRows rows={1} /> : null}
      {forms.error ? <ErrorState error={forms.error} onRetry={forms.refetch} compact /> : null}
      <div className="flex items-center gap-1.5">
        <Select
          value={value.name}
          onValueChange={(name) => {
            onChange({ kind: 'catalog', name });
          }}
        >
          <SelectTrigger aria-label={t('launchFormCatalogName')} className="flex-1">
            <SelectValue placeholder={t('launchFormCatalogName')}>
              {value.name || undefined}
            </SelectValue>
          </SelectTrigger>
          <SelectContent>
            {forms.data?.items.map((form) => (
              <SelectItem key={form.name} value={form.name} disabled={!form.published}>
                {form.title} · {form.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button
          type="button"
          variant="outline"
          size="icon"
          className="size-9 shrink-0"
          title={t('formsCreate')}
          aria-label={t('formsCreate')}
          onClick={() => {
            setCreateOpen(true);
          }}
        >
          <Plus className="size-4" />
        </Button>
      </div>
      {createOpen ? (
        <CreateFormInlineDialog
          open={createOpen}
          onOpenChange={setCreateOpen}
          onCreated={(formName) => {
            onChange({ kind: 'catalog', name: formName });
          }}
        />
      ) : null}
      {forms.data && forms.data.total > 20 ? (
        <div className="flex justify-end gap-2">
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={offset === 0}
            onClick={() => {
              setOffset((previous) => Math.max(0, previous - 20));
            }}
          >
            {t('previous')}
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={offset + 20 >= forms.data.total}
            onClick={() => {
              setOffset((previous) => previous + 20);
            }}
          >
            {t('next')}
          </Button>
        </div>
      ) : null}
    </div>
  );
}

/** The catalog selection owns its readonly summary, loading and failure states. */
function CatalogFormSelection({
  readOnly,
  catalog,
  onChange,
  selected,
}: Readonly<{
  readOnly: boolean;
  catalog: CatalogForm;
  onChange: (value: CatalogForm) => void;
  selected: UseQueryResult<Awaited<ReturnType<typeof api.getForm>>>;
}>) {
  const t = useText();
  return (
    <>
      {readOnly ? (
        <p className="break-words text-sm">{catalog.name}</p>
      ) : (
        <CatalogFormPicker value={catalog} onChange={onChange} />
      )}
      <p className="text-xs text-muted-foreground">{t('launchFormPinNote')}</p>
      {selected.isFetching ? <SkeletonRows rows={2} /> : null}
      {selected.error ? (
        <ErrorState error={selected.error} onRetry={selected.refetch} compact />
      ) : null}
    </>
  );
}

export function FormDefinitionEditor<
  InlineData extends object = object,
  SchemaData extends object = object,
>({
  value,
  readOnly,
  onApply,
  onClose,
  title,
  missingMessage,
  inlineAccessory,
  schemaAccessory,
}: Readonly<{
  value: LaunchForm | undefined;
  readOnly: boolean;
  onApply: (value: LaunchForm) => void;
  onClose: () => void;
  title: string;
  missingMessage: string;
  schemaAccessory?: AccessorySlot<{ schema: unknown }, SchemaData>;
  inlineAccessory?: AccessorySlot<
    { draft: FormDraft; onChange: (draft: FormDraft) => void },
    InlineData
  >;
}>) {
  const t = useText();
  const { can } = useSession();
  const [kind, setKind] = useState<LaunchForm['kind']>(value?.kind ?? 'inline');
  const [draft, setDraft] = useState(() => initialDefinitionDraft(value, title));
  const [catalog, setCatalog] = useState(() => initialCatalogSelection(value));
  const selected = useQuery({
    ...formQuery(catalog.name),
    enabled: catalogSelectionLoadable(can('templates.publish'), kind, catalog),
  });
  const problem = formDraftProblem(draft);
  const catalogReady =
    catalogSelectionLoadable(can('templates.publish'), kind, catalog) &&
    !selected.isError &&
    selected.data?.published === true;
  const selection = definitionSelection(
    kind,
    draft,
    catalog,
    catalogReady ? selected.data?.schema : undefined,
  );
  const { schema } = selection;
  const ready = definitionSelectionReady(kind, !problem, catalogReady ? selected.data : undefined);
  if (readOnly && !value) return <p className="text-sm text-muted-foreground">{missingMessage}</p>;
  return (
    <div className="flex min-h-0 min-w-0 flex-col gap-4">
      <div className="flex min-h-0 flex-col gap-4 overflow-y-auto pr-1">
        {!readOnly ? (
          <Select
            value={kind}
            onValueChange={(next) => {
              if (next === 'inline' || next === 'catalog') setKind(next);
            }}
          >
            <SelectTrigger aria-label={t('launchFormOrigin')}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="inline">{t('launchFormInline')}</SelectItem>
              <SelectItem value="catalog">{t('launchFormCatalog')}</SelectItem>
            </SelectContent>
          </Select>
        ) : null}
        {kind === 'inline' ? (
          <>
            <FormEditor draft={draft} onChange={setDraft} readOnly={readOnly} />
            {!readOnly ? (
              <FormAccessory slot={inlineAccessory} state={{ draft, onChange: setDraft }} />
            ) : null}
          </>
        ) : (
          <CatalogFormSelection
            readOnly={readOnly}
            catalog={catalog}
            onChange={setCatalog}
            selected={selected}
          />
        )}
        {schema ? (
          <section
            aria-label={t('formPreviewTitle')}
            className="flex min-w-0 flex-col gap-2 border-t border-border pt-4"
          >
            <h3 className="text-sm font-medium">{t('formPreviewTitle')}</h3>
            <FormPreview schema={schema} readOnly={readOnly} />
            <FormAccessory slot={schemaAccessory} state={{ schema }} />
          </section>
        ) : null}
        {!readOnly && kind === 'inline' && problem ? (
          <p role="alert" className="text-sm text-danger">
            {t(FORM_DRAFT_PROBLEM_MESSAGES[problem])}
          </p>
        ) : null}
      </div>
      <div className="flex shrink-0 justify-end gap-2 border-t border-border pt-4">
        <Button type="button" variant="outline" onClick={onClose}>
          {t(readOnly ? 'close' : 'cancel')}
        </Button>
        {!readOnly ? (
          <Button
            type="button"
            disabled={!ready}
            onClick={() => {
              onApply(selection.value);
            }}
          >
            {t('launchFormApply')}
          </Button>
        ) : null}
      </div>
    </div>
  );
}

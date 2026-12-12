import { useState, type Dispatch, type SetStateAction } from 'react';
import { useQuery, type UseQueryResult } from '@tanstack/react-query';
import { api, type ResourceObject, type ResourceTypeSpec, type Source } from '@/api';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { FilterSelect } from '@/components/urm/list-controls';
import { useResourcePage } from '@/components/urm/resource-selection';
import { ErrorState, SkeletonRows } from '@/components/urm/states';
import { safeFormLiteral, schemaObject } from './schema-model';
import { fieldOptions, type FormFieldDraft } from './form-editor-model';

function choiceLabels(field: FormFieldDraft, options: string[], emptyLabel: string): string[] {
  if (field.optionLabels !== '') return field.optionLabels.split('\n');
  return options.map(
    (option) =>
      Array.from(option.replace(/\p{Cc}/gu, ' ').trim())
        .slice(0, 160)
        .join('') || emptyLabel,
  );
}

function selectedResourceChoices(
  field: FormFieldDraft,
  options: string[],
  labels: string[],
  value: string,
  label: string,
  checked: boolean,
): FormFieldDraft | null {
  if (!safeFormLiteral(value) || !safeFormLiteral(label)) return null;
  if (checked && (options.includes(value) || options.length >= 100)) return null;
  const pairs = options.map((option, index) => [option, labels[index] ?? option] as const);
  const next = checked
    ? [...pairs, [value, label] as const]
    : pairs.filter(([option]) => option !== value);
  const nextOptions = next.map(([option]) => option);
  const nextLabels = next.map(([, title]) => title);
  const choices = { enum: nextOptions, 'x-urm-enum-labels': nextLabels };
  const baseChoices =
    field.kind === 'list' ? { items: { ...schemaObject(field.base.items), ...choices } } : choices;
  return {
    ...field,
    options: nextOptions.join('\n'),
    optionLabels: nextLabels.join('\n'),
    base: { ...field.base, ...baseChoices },
  };
}

type ChoiceToggle = (value: string, label: string, checked: boolean) => void;

function ResourceSourceRows({
  sources,
  options,
  canGroups,
  selectedSource,
  onSource,
  toggle,
}: Readonly<{
  sources: { id: string; name: string; kind: string }[] | undefined;
  options: string[];
  canGroups: boolean;
  selectedSource: string;
  onSource: (name: string) => void;
  toggle: ChoiceToggle;
}>) {
  const t = useText();
  return sources
    ?.filter(
      ({ id, name, kind }) => safeFormLiteral(id) && safeFormLiteral(name) && safeFormLiteral(kind),
    )
    .map(({ id, name, kind }) => (
      <div key={id} className="flex flex-wrap items-center gap-2">
        <label className="flex items-center gap-2 text-xs">
          <Checkbox
            checked={options.includes(id)}
            disabled={!options.includes(id) && options.length >= 100}
            onCheckedChange={(checked) => {
              toggle(id, `${name} · ${kind}`, checked === true);
            }}
          />
          {name} · {kind}
        </label>
        {canGroups ? (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            aria-pressed={selectedSource === name}
            onClick={() => {
              onSource(name);
            }}
          >
            {t('formResourceGroups')}
          </Button>
        ) : null}
      </div>
    ));
}

function ResourceGroupRows({
  groups,
  options,
  toggle,
}: Readonly<{
  groups: Awaited<ReturnType<typeof api.listSourceGroups>>['items'] | undefined;
  options: string[];
  toggle: ChoiceToggle;
}>) {
  return groups
    ?.filter((group) => safeFormLiteral(group.display_name))
    .map((group) => (
      <label key={group.id} className="flex items-center gap-2 text-xs">
        <Checkbox
          checked={group.external_id !== null && options.includes(group.external_id)}
          disabled={
            group.external_id === null ||
            !safeFormLiteral(group.external_id) ||
            !group.management_available ||
            (!options.includes(group.external_id) && options.length >= 100)
          }
          onCheckedChange={(checked) => {
            if (
              group.external_id &&
              safeFormLiteral(group.external_id) &&
              group.management_available
            )
              toggle(group.external_id, group.display_name, checked === true);
          }}
        />
        {group.display_name} · {group.external_id ?? '—'}
      </label>
    ));
}

function resourceChoiceLabel(type: ResourceTypeSpec, object: ResourceObject): string {
  const preferred = ['display_name', 'name', 'title'];
  for (const name of preferred) {
    const value = object.attributes[name];
    if (typeof value === 'string' && value.trim()) return value.trim();
  }
  const title = type.attributes.find((attribute) => attribute.title)?.name;
  const fallback = title === undefined ? undefined : object.attributes[title];
  return typeof fallback === 'string' && fallback.trim() ? fallback.trim() : object.ref.external_id;
}

function ResourceObjectRows({
  type,
  page,
  options,
  labels,
  toggle,
}: Readonly<{
  type: ResourceTypeSpec;
  page: ReturnType<typeof useResourcePage>;
  options: string[];
  labels: string[];
  toggle: ChoiceToggle;
}>) {
  const t = useText();
  if (page.isPending) return <SkeletonRows rows={2} />;
  if (page.error) return <ErrorState error={page.error} onRetry={page.refetch} compact />;
  if (!page.data.items.length)
    return <p className="text-xs text-muted-foreground">{t('formResourceObjectsEmpty')}</p>;
  return (
    <div className="flex max-h-56 flex-col gap-2 overflow-y-auto rounded-md border border-border p-2">
      {page.data.items.map((object) => {
        const value = object.ref.external_id;
        const label = resourceChoiceLabel(type, object);
        const current = options.indexOf(value);
        const checked = current !== -1;
        const collision = checked && labels[current] !== label;
        return (
          <label
            key={`${object.ref.source_id}:${object.ref.resource_type}:${value}`}
            className="flex min-w-0 flex-col gap-1 text-xs"
          >
            <span className="flex min-w-0 items-start gap-2">
              <Checkbox
                aria-label={label}
                checked={checked}
                disabled={collision || (!checked && options.length >= 100)}
                onCheckedChange={(next) => {
                  toggle(value, label, next === true);
                }}
              />
              <span className="min-w-0 break-words [overflow-wrap:anywhere]">
                {label} · {value}
              </span>
            </span>
            {collision ? (
              <span role="alert" className="text-danger">
                {t('formResourceChoiceCollision')}
              </span>
            ) : null}
          </label>
        );
      })}
    </div>
  );
}

function ResourceGroupChoices({
  canGroups,
  source,
  groups,
  query,
  offset,
  options,
  toggle,
  onQuery,
  onOffset,
}: Readonly<{
  canGroups: boolean;
  source: string;
  groups: Pick<
    UseQueryResult<Awaited<ReturnType<typeof api.listSourceGroups>>>,
    'data' | 'error' | 'refetch'
  >;
  query: string;
  offset: number;
  options: string[];
  toggle: ChoiceToggle;
  onQuery: (query: string) => void;
  onOffset: (offset: number) => void;
}>) {
  const t = useText();
  if (!canGroups) return null;
  return (
    <>
      {groups.error ? <ErrorState error={groups.error} onRetry={groups.refetch} compact /> : null}
      {source ? (
        <Input
          type="search"
          aria-label={t('formResourceSearchGroups')}
          value={query}
          onChange={(event) => {
            onQuery(event.target.value);
          }}
        />
      ) : null}
      <ResourceGroupRows groups={groups.data?.items} options={options} toggle={toggle} />
      {groups.data ? (
        <div className="flex gap-2">
          <Button
            type="button"
            variant="outline"
            disabled={offset === 0}
            onClick={() => {
              onOffset(Math.max(0, offset - 20));
            }}
          >
            {t('previous')}
          </Button>
          <Button
            type="button"
            variant="outline"
            disabled={offset + 20 >= groups.data.total}
            onClick={() => {
              onOffset(offset + 20);
            }}
          >
            {t('next')}
          </Button>
        </div>
      ) : null}
    </>
  );
}

function ResourceObjectSearch({
  draft,
  onDraft,
  onSearch,
}: Readonly<{ draft: string; onDraft: (value: string) => void; onSearch: () => void }>) {
  const t = useText();
  return (
    <form
      className="flex gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        onSearch();
      }}
    >
      <Input
        aria-label={t('formResourceObjectsSearch')}
        value={draft}
        onChange={(event) => {
          onDraft(event.target.value);
        }}
      />
      <Button type="submit" variant="outline">
        {t('formResourceObjectsSearch')}
      </Button>
    </form>
  );
}

function ResourceObjectPager({
  page,
  cursors,
  setCursors,
}: Readonly<{
  page: ReturnType<typeof useResourcePage>;
  cursors: (string | null)[];
  setCursors: Dispatch<SetStateAction<(string | null)[]>>;
}>) {
  const t = useText();
  if (!page.data) return null;
  const data = page.data;
  return (
    <div className="flex gap-2">
      <Button
        type="button"
        variant="outline"
        disabled={cursors.length <= 1 || page.isFetching}
        onClick={() => {
          setCursors((previous) => previous.slice(0, -1));
        }}
      >
        {t('previous')}
      </Button>
      <Button
        type="button"
        variant="outline"
        disabled={!data.next_cursor || page.isFetching}
        onClick={() => {
          if (data.next_cursor) setCursors((previous) => [...previous, data.next_cursor]);
        }}
      >
        {t('next')}
      </Button>
    </div>
  );
}

function ManualSourceEntry({
  draft,
  onDraft,
  onApply,
}: Readonly<{
  draft: string;
  onDraft: (value: string) => void;
  onApply: (source: string) => void;
}>) {
  const t = useText();
  return (
    <div className="flex flex-col gap-2">
      <Input
        aria-label={`${t('formResourceSources')} · ${t('sourceNameLabel')}`}
        value={draft}
        onChange={(event) => {
          onDraft(event.target.value);
        }}
      />
      <Button
        type="button"
        variant="outline"
        disabled={!draft.trim() || !safeFormLiteral(draft)}
        onClick={() => {
          onApply(draft.trim());
        }}
      >
        {t('formResourceGroups')}
      </Button>
    </div>
  );
}

function ResourceObjectChoices({
  source,
  sourceChoices,
  sources,
  providers,
  sourceObject,
  objectTypes,
  objectType,
  objectTypeSpec,
  onSourceChange,
  onTypeChange,
  searchDraft,
  onSearchDraft,
  onSearch,
  objectPage,
  options,
  labels,
  toggle,
  cursors,
  setCursors,
}: Readonly<{
  source: string;
  sourceChoices: readonly Source[];
  sources: Pick<UseQueryResult<Awaited<ReturnType<typeof api.listSources>>>, 'error' | 'refetch'>;
  providers: Pick<
    UseQueryResult<Awaited<ReturnType<typeof api.listProviders>>>,
    'error' | 'refetch' | 'isPending'
  >;
  sourceObject: Source | undefined;
  objectTypes: ResourceTypeSpec[];
  objectType: string;
  objectTypeSpec: ResourceTypeSpec | undefined;
  onSourceChange: (name: string) => void;
  onTypeChange: (name: string) => void;
  searchDraft: string;
  onSearchDraft: (value: string) => void;
  onSearch: () => void;
  objectPage: ReturnType<typeof useResourcePage>;
  options: string[];
  labels: string[];
  toggle: ChoiceToggle;
  cursors: (string | null)[];
  setCursors: Dispatch<SetStateAction<(string | null)[]>>;
}>) {
  const t = useText();
  return (
    <div className="flex flex-col gap-2 border-t border-border pt-2">
      <h4 className="text-xs">{t('formResourceObjects')}</h4>
      <p className="text-xs text-muted-foreground">{t('formResourceObjectsHelp')}</p>
      {sources.error ? (
        <ErrorState error={sources.error} onRetry={sources.refetch} compact />
      ) : null}
      {providers.error ? (
        <ErrorState error={providers.error} onRetry={providers.refetch} compact />
      ) : null}
      <FilterSelect
        label={t('formResourceObjectsSource')}
        value={source}
        options={sourceChoices.map((item) => ({ value: item.name, label: item.name }))}
        onChange={onSourceChange}
      />
      {sourceObject ? (
        <FilterSelect
          label={t('formResourceObjectsType')}
          value={objectType}
          options={objectTypes.map((item) => ({ value: item.name, label: item.title }))}
          onChange={onTypeChange}
        />
      ) : null}
      {sourceObject && !objectTypes.length && !providers.isPending ? (
        <p className="text-xs text-muted-foreground">{t('formResourceObjectsUnsupported')}</p>
      ) : null}
      {objectTypeSpec?.read.search ? (
        <ResourceObjectSearch draft={searchDraft} onDraft={onSearchDraft} onSearch={onSearch} />
      ) : null}
      {objectTypeSpec ? (
        <>
          <ResourceObjectRows
            type={objectTypeSpec}
            page={objectPage}
            options={options}
            labels={labels}
            toggle={toggle}
          />
          <ResourceObjectPager page={objectPage} cursors={cursors} setCursors={setCursors} />
        </>
      ) : null}
    </div>
  );
}

/** Only explicitly selected identifiers and labels become frozen enum literals. */
export function ResourceChoicePicker({
  field,
  onChange,
}: Readonly<{
  field: FormFieldDraft;
  onChange: (field: FormFieldDraft) => void;
}>) {
  const { can } = useSession();
  const t = useText();
  const [open, setOpen] = useState(false);
  const [source, setSource] = useState('');
  const [sourceDraft, setSourceDraft] = useState('');
  const [offset, setOffset] = useState(0);
  const [query, setQuery] = useState('');
  const [objectType, setObjectType] = useState('');
  const [objectSearchDraft, setObjectSearchDraft] = useState('');
  const [objectSearch, setObjectSearch] = useState('');
  const [objectCursors, setObjectCursors] = useState<(string | null)[]>([null]);
  const canSources = can('sources.manage');
  const canGroups = can('access.manage');
  const permitted = canSources || canGroups;
  const sources = useQuery({
    queryKey: ['form-resource-sources'],
    queryFn: api.listSources,
    enabled: canSources && open,
  });
  const providers = useQuery({
    queryKey: ['form-resource-providers'],
    queryFn: api.listProviders,
    enabled: canSources && open,
  });
  const groups = useQuery({
    queryKey: ['form-resource-groups', source, query, offset],
    queryFn: () =>
      api.listSourceGroups(source, { ...(query ? { q: query } : {}), limit: 20, offset }),
    enabled: canGroups && open && Boolean(source),
  });
  const sourceObject = sources.data?.find((item) => item.name === source);
  const provider = providers.data?.find((item) => item.kind === sourceObject?.kind);
  const objectTypes = provider?.resources?.types.filter((item) => item.read.list) ?? [];
  const objectTypeSpec = objectTypes.find((item) => item.name === objectType);
  const objectCursor = objectCursors.at(-1) ?? null;
  const objectPage = useResourcePage(
    sourceObject,
    objectTypeSpec,
    objectSearch,
    objectCursor,
    canSources && open,
  );
  if (!permitted) return null;
  const options = fieldOptions(field);
  const labels = choiceLabels(field, options, t('schemaEmptyString'));
  const toggle = (value: string, label: string, checked: boolean) => {
    const next = selectedResourceChoices(field, options, labels, value, label, checked);
    if (next) onChange(next);
  };
  const sourceChoices = canSources ? (sources.data ?? []) : [];
  const sourceError = canSources && sources.error;
  const resetObjectSelection = () => {
    setObjectType('');
    setObjectSearchDraft('');
    setObjectSearch('');
    setObjectCursors([null]);
  };
  const selectSource = (name: string) => {
    setSource(name);
    setOffset(0);
    setQuery('');
    resetObjectSelection();
  };
  return (
    <section className="flex flex-col gap-2">
      <Button
        type="button"
        variant="outline"
        onClick={() => {
          setOpen(!open);
        }}
        aria-expanded={open}
      >
        {t('formResourceChoices')}
      </Button>
      {open ? (
        <>
          {sourceError ? (
            <ErrorState error={sources.error} onRetry={sources.refetch} compact />
          ) : null}
          <h4 className="text-xs">{t('formResourceSources')}</h4>
          {!canSources && canGroups ? (
            <ManualSourceEntry
              draft={sourceDraft}
              onDraft={setSourceDraft}
              onApply={(name) => {
                setSource(name);
                setQuery('');
                setOffset(0);
              }}
            />
          ) : null}
          <ResourceSourceRows
            sources={sourceChoices}
            options={options}
            canGroups={canGroups}
            selectedSource={source}
            toggle={toggle}
            onSource={selectSource}
          />
          <ResourceGroupChoices
            canGroups={canGroups}
            source={source}
            groups={groups}
            query={query}
            offset={offset}
            options={options}
            toggle={toggle}
            onOffset={setOffset}
            onQuery={(next) => {
              setQuery(next);
              setOffset(0);
            }}
          />
          {canSources ? (
            <ResourceObjectChoices
              source={source}
              sourceChoices={sourceChoices}
              sources={sources}
              providers={providers}
              sourceObject={sourceObject}
              objectTypes={objectTypes}
              objectType={objectType}
              objectTypeSpec={objectTypeSpec}
              onSourceChange={selectSource}
              onTypeChange={(name) => {
                setObjectType(name);
                setObjectSearchDraft('');
                setObjectSearch('');
                setObjectCursors([null]);
              }}
              searchDraft={objectSearchDraft}
              onSearchDraft={setObjectSearchDraft}
              onSearch={() => {
                setObjectSearch(objectSearchDraft);
                setObjectCursors([null]);
              }}
              objectPage={objectPage}
              options={options}
              labels={labels}
              toggle={toggle}
              cursors={objectCursors}
              setCursors={setObjectCursors}
            />
          ) : null}
        </>
      ) : null}
    </section>
  );
}

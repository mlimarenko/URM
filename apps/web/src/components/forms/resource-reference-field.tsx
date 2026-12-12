import { useState, type Dispatch, type ReactNode, type SetStateAction } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api, type ResourceRef, type ResourceTypeSpec, type Source } from '@/api';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { FilterSelect } from '@/components/urm/list-controls';
import { ErrorState, NoPermission, SkeletonRows } from '@/components/urm/states';
import { useResourcePage } from '@/components/urm/resource-selection';
import { isResourceRef, sameRef } from '@/lib/resource-identity';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';

function selectedReferences(value: unknown, multiple: boolean): ResourceRef[] {
  if (multiple) return Array.isArray(value) ? value.filter(isResourceRef) : [];
  return isResourceRef(value) ? [value] : [];
}

function SelectedReferences({
  values,
  readOnly,
  change,
}: Readonly<{
  values: ResourceRef[];
  readOnly: boolean;
  change: (refs: ResourceRef[]) => void;
}>) {
  const t = useText();
  return (
    <>
      {values.map((ref) => (
        <div className="flex min-w-0 items-start gap-2" key={JSON.stringify(ref)}>
          <span className="min-w-0 flex-1 break-words text-xs [overflow-wrap:anywhere]">
            {ref.source_id} · {ref.resource_type} · {ref.external_id}
          </span>
          {readOnly ? null : (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              aria-label={t('resourceReferenceRemove', { name: ref.external_id })}
              onClick={() => {
                change(values.filter((item) => !sameRef(item, ref)));
              }}
            >
              {t('resourceClear')}
            </Button>
          )}
        </div>
      ))}
    </>
  );
}

function ReferenceResults({
  page,
  values,
  multiple,
  change,
  cursors,
  setCursors,
}: Readonly<{
  page: ReturnType<typeof useResourcePage>;
  values: ResourceRef[];
  multiple: boolean;
  change: (refs: ResourceRef[]) => void;
  cursors: (string | null)[];
  setCursors: Dispatch<SetStateAction<(string | null)[]>>;
}>) {
  const t = useText();
  if (!page.data || page.isError) return null;
  const data = page.data;
  return (
    <>
      {!data.items.length ? <p>{t('resourceEmpty')}</p> : null}
      <div className="flex max-h-56 flex-col gap-2 overflow-y-auto">
        {data.items.map(({ ref }) => {
          const checked = values.some((item) => sameRef(item, ref));
          return (
            <label className="flex min-w-0 items-start gap-2 text-xs" key={JSON.stringify(ref)}>
              <Checkbox
                aria-label={t('resourceSelect', { name: ref.external_id })}
                checked={checked}
                disabled={page.isFetching || (!checked && multiple && values.length >= 128)}
                onCheckedChange={(next) => {
                  if (next !== true) {
                    change(values.filter((item) => !sameRef(item, ref)));
                  } else if (multiple) {
                    change([...values, { ...ref }]);
                  } else {
                    change([{ ...ref }]);
                  }
                }}
              />
              <span className="min-w-0 break-words [overflow-wrap:anywhere]">
                {ref.external_id}
              </span>
            </label>
          );
        })}
      </div>
      <div className="flex flex-wrap gap-2">
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={cursors.length === 1 || page.isFetching}
          onClick={() => {
            setCursors((previous) => previous.slice(0, -1));
          }}
        >
          {t('previous')}
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={!data.next_cursor || page.isFetching}
          onClick={() => {
            if (data.next_cursor) setCursors((previous) => [...previous, data.next_cursor]);
          }}
        >
          {t('next')}
        </Button>
      </div>
    </>
  );
}

function ReferenceControls({
  scope,
  sourceId,
  sourceOptions,
  source,
  types,
  typeName,
  typesPending,
  draft,
  onSource,
  onType,
  onDraft,
  onSearch,
}: Readonly<{
  scope?: { source: Source; types: ResourceTypeSpec[] } | undefined;
  sourceId: string;
  sourceOptions: readonly Source[];
  source: Source | undefined;
  types: ResourceTypeSpec[];
  typeName: string;
  typesPending: boolean;
  draft: string;
  onSource: (id: string) => void;
  onType: (name: string) => void;
  onDraft: (value: string) => void;
  onSearch: () => void;
}>) {
  const t = useText();
  const type = types.find((item) => item.name === typeName);
  return (
    <>
      <div className="flex flex-wrap gap-2">
        {scope ? (
          <p className="text-xs text-muted-foreground">
            {t('resourceReferenceSource')}: {scope.source.name}
          </p>
        ) : (
          <FilterSelect
            label={t('resourceReferenceSource')}
            value={sourceId}
            options={sourceOptions.map((item) => ({ value: item.id, label: item.name }))}
            onChange={onSource}
          />
        )}
        {source ? (
          <FilterSelect
            label={t('resourceType')}
            value={typeName}
            options={types.map((item) => ({ value: item.name, label: item.title }))}
            onChange={onType}
          />
        ) : null}
      </div>
      {source && !types.length && !typesPending ? <p>{t('resourcesUnsupported')}</p> : null}
      {type && !type.read.list ? <p>{t('resourceErrorUnsupported')}</p> : null}
      {type?.read.search ? (
        <div className="flex gap-2">
          <Input
            aria-label={t('resourceSearch')}
            value={draft}
            onChange={(event) => {
              onDraft(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault();
                onSearch();
              }
            }}
          />
          <Button type="button" onClick={onSearch}>
            {t('resourceSearch')}
          </Button>
        </div>
      ) : null}
    </>
  );
}

function ReferencePicker({
  scope,
  values,
  multiple,
  emptyList,
  change,
}: Readonly<{
  scope?: { source: Source; types: ResourceTypeSpec[] } | undefined;
  values: ResourceRef[];
  multiple: boolean;
  emptyList: boolean;
  change: (refs: ResourceRef[]) => void;
}>) {
  const t = useText();
  const [pickedSourceId, setPickedSourceId] = useState('');
  const [typeName, setTypeName] = useState('');
  const [draft, setDraft] = useState('');
  const [search, setSearch] = useState('');
  const [cursors, setCursors] = useState<(string | null)[]>([null]);
  const sources = useQuery({
    queryKey: ['sources'],
    queryFn: api.listSources,
    enabled: !scope,
  });
  const providers = useQuery({
    queryKey: ['providers'],
    queryFn: api.listProviders,
    enabled: !scope,
  });
  const sourceId = scope?.source.id ?? pickedSourceId;
  const source = scope?.source ?? sources.data?.find((item) => item.id === sourceId);
  const types =
    scope?.types ??
    providers.data?.find((item) => item.kind === source?.kind)?.resources?.types ??
    [];
  const type = types.find((item) => item.name === typeName);
  const cursor = cursors.at(-1) ?? null;
  const page = useResourcePage(source, type, search, cursor);
  const resetSearch = () => {
    setDraft('');
    setSearch('');
    setCursors([null]);
  };
  const applySearch = () => {
    setSearch(draft);
    setCursors([null]);
  };
  return (
    <>
      {sources.error ? <ErrorState error={sources.error} onRetry={sources.refetch} /> : null}
      {providers.error ? <ErrorState error={providers.error} onRetry={providers.refetch} /> : null}
      <ReferenceControls
        scope={scope}
        sourceId={sourceId}
        sourceOptions={sources.data ?? []}
        source={source}
        types={types}
        typeName={typeName}
        typesPending={providers.isPending}
        draft={draft}
        onSource={(id) => {
          setPickedSourceId(id);
          setTypeName('');
          resetSearch();
        }}
        onType={(name) => {
          setTypeName(name);
          resetSearch();
        }}
        onDraft={setDraft}
        onSearch={applySearch}
      />
      {page.isFetching ? <SkeletonRows /> : null}
      {page.error ? <ErrorState error={page.error} onRetry={page.refetch} /> : null}
      <ReferenceResults
        page={page}
        values={values}
        multiple={multiple}
        change={change}
        cursors={cursors}
        setCursors={setCursors}
      />
      {emptyList ? (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          onClick={() => {
            change([]);
          }}
        >
          {t('resourceReferenceEmpty')}
        </Button>
      ) : null}
    </>
  );
}

/** One reference control for scalar and list projections of resource attributes. */
export function ResourceReferenceField({
  title,
  label,
  help,
  value,
  multiple,
  readOnly,
  scope,
  onChange,
}: Readonly<{
  title: string;
  label: ReactNode;
  help: ReactNode;
  value: unknown;
  multiple: boolean;
  readOnly: boolean;
  /** Pins the reference source and limits the declared types the caller already accepted. */
  scope?: { source: Source; types: ResourceTypeSpec[] };
  onChange: (value: unknown) => void;
}>) {
  const { can } = useSession();
  const allowed = can('sources.manage') && !readOnly;
  const values = selectedReferences(value, multiple);
  const change = (refs: ResourceRef[]) => {
    onChange(multiple ? refs : refs[0]);
  };
  return (
    <fieldset
      className="flex min-w-0 flex-col gap-2 sm:col-span-2"
      aria-label={title}
      disabled={!allowed}
    >
      <legend className="mb-2">{label}</legend>
      <SelectedReferences values={values} readOnly={readOnly} change={change} />
      {!readOnly && !can('sources.manage') ? <NoPermission permission="sources.manage" /> : null}
      {allowed ? (
        <ReferencePicker
          scope={scope}
          values={values}
          multiple={multiple}
          emptyList={multiple && value === undefined}
          change={change}
        />
      ) : null}
      {help}
    </fieldset>
  );
}

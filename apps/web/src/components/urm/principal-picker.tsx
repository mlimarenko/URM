import { useEffect, useId, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Plus, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { usePrincipalNames, type PrincipalLoader } from '@/hooks/use-principal-names';
import { ErrorState, SkeletonRows } from './states';

export interface PrincipalPickerLabels {
  label: string;
  search: string;
  selected: string;
  empty: string;
  unavailable: string;
  shown: (shown: number, total: number) => string;
  remove: (name: string) => string;
}

const SEARCH_LIMIT = 50;
const DEBOUNCE_MS = 300;

export function PrincipalChips({
  ids,
  load,
  namespace,
  labels,
  onRemove,
}: Readonly<{
  ids: readonly string[];
  load: PrincipalLoader;
  namespace: string;
  labels: PrincipalPickerLabels;
  onRemove?: ((id: string) => void) | undefined;
}>) {
  const { names, query } = usePrincipalNames(ids, load, namespace);
  if (!ids.length) return null;
  return (
    <div className="flex min-w-0 flex-col gap-2">
      {query.error ? <ErrorState error={query.error} onRetry={query.refetch} compact /> : null}
      <ul className="flex flex-wrap gap-2" aria-label={labels.selected}>
        {ids.map((id) => {
          const name = names.get(id) ?? labels.unavailable;
          return (
            <li
              key={id}
              className="flex max-w-full items-center gap-1 rounded-md bg-muted px-2 py-1 text-sm"
            >
              <span className="break-words">{query.isPending && !names.size ? '…' : name}</span>
              {onRemove ? (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  className="size-6 shrink-0"
                  aria-label={labels.remove(name)}
                  onClick={() => {
                    onRemove(id);
                  }}
                >
                  <X className="size-3.5" aria-hidden="true" />
                </Button>
              ) : null}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** One named principal picker for explicit recipients and grant scope. */
export function PrincipalPicker({
  value,
  onChange,
  load,
  namespace,
  labels,
  multiple = true,
  max = 100,
}: Readonly<{
  value: readonly string[];
  onChange: (ids: string[]) => void;
  load: PrincipalLoader;
  namespace: string;
  labels: PrincipalPickerLabels;
  multiple?: boolean;
  max?: number;
}>) {
  const id = useId();
  const [search, setSearch] = useState('');
  const [debounced, setDebounced] = useState('');
  useEffect(() => {
    const timer = setTimeout(() => {
      setDebounced(search.trim());
    }, DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [search]);
  const list = useQuery({
    queryKey: [namespace, 'principal-search', debounced],
    queryFn: ({ signal }) =>
      load({ ...(debounced ? { search: debounced } : {}), limit: SEARCH_LIMIT }, signal),
    retry: false,
  });
  const items = list.data?.items ?? [];
  const update = (ids: string[]) => {
    onChange(multiple ? ids : ids.slice(0, 1));
  };
  const add = (principalId: string) => {
    if (value.includes(principalId) || value.length >= max) return;
    update([...value, principalId]);
  };
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <label className="text-sm font-medium" htmlFor={id}>
        {labels.label}
      </label>
      <Input
        id={id}
        value={search}
        maxLength={160}
        placeholder={labels.search}
        onChange={(event) => {
          setSearch(event.target.value);
        }}
      />
      <PrincipalChips
        ids={value}
        load={load}
        namespace={namespace}
        labels={labels}
        onRemove={(principalId) => {
          update(value.filter((entry) => entry !== principalId));
        }}
      />
      {list.isPending ? <SkeletonRows rows={1} /> : null}
      {list.error ? <ErrorState error={list.error} onRetry={list.refetch} compact /> : null}
      {list.data ? (
        <div className="flex max-h-40 flex-col gap-1 overflow-y-auto rounded-md border border-border p-2">
          {items
            .filter((entry) => !value.includes(entry.id))
            .map((entry) => (
              <Button
                key={entry.id}
                type="button"
                variant="ghost"
                size="sm"
                className="h-auto justify-start whitespace-normal text-left"
                disabled={value.length >= max}
                onClick={() => {
                  add(entry.id);
                }}
              >
                <Plus className="size-3.5 shrink-0" aria-hidden="true" />
                {entry.display_name}
              </Button>
            ))}
          {!items.length ? <p className="text-sm text-muted-foreground">{labels.empty}</p> : null}
          {list.data.total > items.length ? (
            <p className="text-xs text-muted-foreground">
              {labels.shown(items.length, list.data.total)}
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

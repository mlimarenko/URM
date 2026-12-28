import { useEffect, useId, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Plus, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { usePrincipalNames, type PrincipalLoader } from '@/hooks/use-principal-names';
import { useText } from '@/i18n/messages';
import { ErrorState } from './states';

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
  const t = useText();
  const [open, setOpen] = useState(true);
  const busy =
    search.trim() !== debounced || list.isPending || list.isFetching || list.isPlaceholderData;
  const page = !busy && list.isSuccess ? list.data : undefined;
  const items = page?.items ?? [];
  const atLimit = value.length >= max || (!multiple && value.length > 0);
  const options = atLimit ? [] : items.filter((entry) => !value.includes(entry.id));
  const expanded = open && options.length > 0;
  const listId = `${id}-list`;
  const optionId = (index: number) => `${listId}-${String(index)}`;
  const context = JSON.stringify([namespace, debounced, multiple, max, value]);
  const [cursor, setCursor] = useState<{
    context: string;
    page: typeof page;
    index: number;
  } | null>(null);
  // Discard the cursor even if a previous query or selection is later restored.
  if (cursor && (cursor.context !== context || cursor.page !== page)) setCursor(null);
  const index = expanded && cursor?.context === context && cursor.page === page ? cursor.index : -1;
  const active = options[index];
  const activeId = active ? optionId(index) : undefined;

  useEffect(() => {
    if (activeId) document.getElementById(activeId)?.scrollIntoView?.({ block: 'nearest' });
  }, [activeId]);

  useEffect(() => {
    if (!expanded) return;
    // Handle Escape before the surrounding dialog's document capture listener.
    const closeList = (event: KeyboardEvent) => {
      if (
        event.key !== 'Escape' ||
        event.isComposing ||
        event.target !== document.getElementById(id)
      ) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      setCursor(null);
      setOpen(false);
    };
    window.addEventListener('keydown', closeList, true);
    return () => {
      window.removeEventListener('keydown', closeList, true);
    };
  }, [expanded, id]);

  const focusSearch = () => {
    document.getElementById(id)?.focus();
  };
  const update = (ids: string[]) => {
    setCursor(null);
    onChange(multiple ? ids : ids.slice(0, 1));
    focusSearch();
  };
  const add = (principalId: string) => {
    if (!expanded || atLimit || value.includes(principalId)) return;
    if (!options.some((entry) => entry.id === principalId)) return;
    update([...value, principalId]);
  };
  let status = '';
  if (busy) status = t('principalSearchPending');
  else if (page && atLimit) status = t('principalSelectionLimit');
  else if (page && !items.length) status = labels.empty;
  else if (page && !options.length) status = t('principalPageSelected');
  const error = !busy && list.error;
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <label className="text-sm font-medium" htmlFor={id}>
        {labels.label}
      </label>
      <Input
        id={id}
        role="combobox"
        aria-autocomplete="list"
        aria-expanded={expanded}
        aria-controls={expanded ? listId : undefined}
        aria-activedescendant={activeId}
        aria-describedby={error ? `${id}-error` : `${id}-status`}
        autoComplete="off"
        value={search}
        maxLength={160}
        placeholder={labels.search}
        onFocus={() => setOpen(true)}
        onClick={() => setOpen(true)}
        onBlur={() => setCursor(null)}
        onChange={(event) => {
          setCursor(null);
          setOpen(true);
          setSearch(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === 'Enter') {
            event.preventDefault();
            event.stopPropagation();
            if (active) add(active.id);
            return;
          }
          if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
          event.preventDefault();
          setOpen(true);
          if (!options.length) return;
          const last = options.length - 1;
          const next =
            event.key === 'ArrowDown' ? Math.min(index + 1, last) : Math.max(index - 1, 0);
          setCursor({ context, page, index: index < 0 && event.key === 'ArrowUp' ? last : next });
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
      <div
        id={`${id}-status`}
        role="status"
        aria-atomic="true"
        className="text-sm text-muted-foreground"
      >
        {status}
        {page && expanded ? (
          <span className={page.total > items.length ? 'block text-xs' : 'sr-only'}>
            {labels.shown(options.length, page.total)}
          </span>
        ) : null}
      </div>
      {error ? (
        <div id={`${id}-error`}>
          <ErrorState
            error={error}
            compact
            onRetry={() => {
              focusSearch();
              void list.refetch();
            }}
          />
        </div>
      ) : null}
      {expanded ? (
        <div
          id={listId}
          role="listbox"
          aria-label={labels.label}
          className="flex max-h-40 flex-col gap-1 overflow-y-auto rounded-md border border-border p-2"
        >
          {options.map((entry, position) => (
            <button
              key={entry.id}
              id={optionId(position)}
              type="button"
              role="option"
              aria-selected={position === index}
              tabIndex={-1}
              className="flex min-w-0 shrink-0 items-center gap-2 rounded-md px-3 py-2 text-left text-sm hover:bg-muted aria-selected:bg-muted aria-selected:ring-2 aria-selected:ring-inset aria-selected:ring-foreground"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => add(entry.id)}
            >
              <Plus className="size-3.5 shrink-0" aria-hidden="true" />
              <span className="min-w-0 break-words">{entry.display_name}</span>
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

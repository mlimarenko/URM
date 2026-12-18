import { useEffect, useMemo, useRef, useState } from 'react';
import { Search } from 'lucide-react';
import type { ActionDefinition, ProcessNode } from '@/api';
import { useLanguage } from '@/i18n/context';
import { cn } from '@/lib/utils';
import { useText } from '@/i18n/messages';
import { nodeDisplayLabel } from './model/node-label';

export interface GraphSearchProps {
  nodes: readonly ProcessNode[];
  catalog?: readonly ActionDefinition[] | undefined;
  open: boolean;
  onSelect: (id: string) => void;
  onClose: () => void;
}

/** Поиск по имени и по сырому id (технический контекст), плюс поля узла. */
function haystack(
  node: ProcessNode,
  language: 'ru' | 'en',
  catalog: readonly ActionDefinition[] = [],
): string {
  return [
    nodeDisplayLabel(node, language, catalog),
    node.id,
    node.action,
    node.until,
    node.template,
  ]
    .filter((part): part is string => part !== undefined)
    .join(' ')
    .toLowerCase();
}

/**
 * Node search box. Ctrl+F on the canvas opens it; typing filters by display
 * name, raw id, action, condition, wait target or subprocess. Enter selects the
 * highlighted node; Escape closes.
 */
export function GraphSearch({
  nodes,
  catalog,
  open,
  onSelect,
  onClose,
}: Readonly<GraphSearchProps>) {
  const t = useText();
  const { language } = useLanguage();
  const [query, setQuery] = useState('');
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const highlighted = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open || document.activeElement === inputRef.current) return;
    opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    inputRef.current?.focus({ preventScroll: true });
  }, [open]);

  const results = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (needle === '') return nodes.slice(0, 8);
    return nodes.filter((node) => haystack(node, language, catalog).includes(needle)).slice(0, 8);
  }, [nodes, query, language, catalog]);

  const activeIndex = Math.min(active, Math.max(results.length - 1, 0));
  useEffect(() => {
    const item = highlighted.current;
    const list = item?.closest('ul');
    if (!item || !list) return;
    const bottom = item.offsetTop + item.offsetHeight;
    if (item.offsetTop < list.scrollTop) list.scrollTop = item.offsetTop;
    else if (bottom > list.scrollTop + list.clientHeight)
      list.scrollTop = bottom - list.clientHeight;
  }, [activeIndex, results, open]);

  if (!open) return null;

  const choose = (id: string): void => {
    onSelect(id);
    onClose();
  };

  const dismiss = () => {
    onClose();
    opener.current?.focus({ preventScroll: true });
  };

  return (
    <div
      role="search"
      aria-label={t('canvasSearchAria')}
      data-testid="graph-search"
      className="absolute left-1/2 top-2 z-20 flex max-h-[calc(100%-1rem)] w-72 max-w-[calc(100%-1rem)] -translate-x-1/2 flex-col rounded-md border border-border bg-popover shadow-md"
    >
      <label className="flex items-center gap-2 border-b border-border px-2.5 py-2">
        <Search className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <input
          ref={inputRef}
          data-testid="graph-search-input"
          aria-label={t('canvasSearchAria')}
          placeholder={t('canvasSearchPlaceholder')}
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setActive(0);
          }}
          onKeyDown={(event) => {
            if (event.key === 'ArrowDown') {
              event.preventDefault();
              setActive(Math.min(activeIndex + 1, Math.max(0, results.length - 1)));
            } else if (event.key === 'ArrowUp') {
              event.preventDefault();
              setActive(Math.max(activeIndex - 1, 0));
            } else if (event.key === 'Enter') {
              event.preventDefault();
              const choice = results[activeIndex];
              if (choice) choose(choice.id);
            } else if (event.key === 'Escape') {
              event.preventDefault();
              dismiss();
            }
          }}
          className="min-w-0 flex-1 rounded-sm bg-transparent text-sm text-foreground outline-none placeholder:text-muted-foreground focus-visible:ring-1 focus-visible:ring-ring"
        />
      </label>
      <ul className="relative max-h-56 overflow-y-auto p-1">
        {results.length === 0 ? (
          <li className="px-2 py-1.5 text-xs text-muted-foreground">{t('canvasSearchEmpty')}</li>
        ) : (
          results.map((node, index) => (
            <li key={node.id}>
              <button
                ref={index === activeIndex ? highlighted : undefined}
                type="button"
                onKeyDown={(event) => {
                  if (event.key === 'Escape') dismiss();
                }}
                data-testid={`graph-search-result-${node.id}`}
                className={cn(
                  'flex w-full cursor-pointer items-center gap-2 rounded-sm px-2 py-1.5 text-left text-sm max-lg:min-h-[44px]',
                  index === activeIndex ? 'bg-accent text-accent-foreground' : 'text-foreground',
                )}
                onMouseEnter={() => {
                  setActive(index);
                }}
                onClick={() => {
                  choose(node.id);
                }}
              >
                <span className="min-w-0 flex-1">
                  <span
                    className="block wrap-anywhere text-sm"
                    title={nodeDisplayLabel(node, language, catalog)}
                  >
                    {nodeDisplayLabel(node, language, catalog)}
                  </span>
                  <span
                    className="block truncate font-mono text-[10px] text-muted-foreground"
                    title={node.id}
                  >
                    {node.id}
                  </span>
                </span>
              </button>
            </li>
          ))
        )}
      </ul>
    </div>
  );
}

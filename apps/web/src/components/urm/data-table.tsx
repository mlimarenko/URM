import {
  Fragment,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import { toast } from 'sonner';
import { ArrowDown, ArrowDownUp, ArrowUp, ChevronRight, Filter, Settings2, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { useLanguage, type Language } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { DEFAULT_PAGE_SIZE } from '@/lib/pagination';
import {
  encodeTableFilters,
  filterValueTexts,
  matchesTableFilter,
  normalizeTableFilters,
  type TableFilterKind,
  type TableFilters,
  type TableFilterValue,
} from '@/lib/table-filters';
import { cn } from '@/lib/utils';
import { ListPagination } from './list-controls';

export interface DataColumn<T> {
  id: string;
  header: string;
  cell: (item: T) => ReactNode;
  required?: boolean;
  defaultHidden?: boolean;
  className?: string;
  getSortValue?: (item: T) => string | number | null | undefined;
  /** Значение колонки для фильтра: ячейка или набор ячеек. */
  getFilterValue?: (
    item: T,
  ) => string | number | boolean | null | undefined | readonly (string | number | boolean)[];
  filter?: {
    kind: TableFilterKind;
    hint?: string;
    options?: readonly { value: string; label: string }[];
  };
}

export interface DataTablePagination {
  page: number;
  pageSize: number;
  total: number;
  onPageChange: (page: number) => unknown;
  onPageSizeChange?: (size: number) => void;
  disabled?: boolean;
}

interface FilterOption {
  value: string;
  label: string;
}

interface TableSort {
  tableId: string;
  columnId: string;
  direction: 'ascending' | 'descending';
}

function sortedRows<T>(
  rows: readonly T[],
  getValue: NonNullable<DataColumn<T>['getSortValue']>,
  direction: TableSort['direction'],
  language: Language,
): T[] {
  const collator = new Intl.Collator(language, { numeric: true, sensitivity: 'base' });
  const factor = direction === 'ascending' ? 1 : -1;
  return rows
    .map((row) => ({ row, value: getValue(row) }))
    .sort((left, right) => {
      if (left.value == null) return right.value == null ? 0 : 1;
      if (right.value == null) return -1;
      return (
        factor *
        (typeof left.value === 'number' && typeof right.value === 'number'
          ? left.value - right.value
          : collator.compare(String(left.value), String(right.value)))
      );
    })
    .map(({ row }) => row);
}

function storedColumns(id: string): string[] | null {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(`urm.table.${id}`) ?? 'null');
    return Array.isArray(value) && value.every((item: unknown) => typeof item === 'string')
      ? value
      : null;
  } catch {
    return null;
  }
}

const MIN_COLUMN_WIDTH = 64;
const MAX_COLUMN_WIDTH = 1200;
const DEFAULT_COLUMN_WIDTH = 220;

function storedWidths(id: string): Record<string, number> {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(`urm.table.widths.${id}`) ?? '{}');
    if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
    return Object.fromEntries(
      Object.entries(value).filter(
        ([, width]) =>
          typeof width === 'number' &&
          Number.isFinite(width) &&
          width >= MIN_COLUMN_WIDTH &&
          width <= MAX_COLUMN_WIDTH,
      ),
    );
  } catch {
    return {};
  }
}

/** Local rows are filtered before paging; an externally paged list is not touched. */
function visibleRows<T>(
  data: readonly T[],
  columns: readonly DataColumn<T>[],
  filters: TableFilters,
  filtering: boolean,
  externalPaged: boolean,
): readonly T[] {
  if (!filtering || externalPaged) return data;
  return data.filter((item) => columns.every((column) => columnMatches(column, item, filters)));
}

/** Browser storage is optional: a disabled quota must not disable the table. */
function persistColumns(id: string, hidden: string[] | null): void {
  try {
    if (hidden === null) localStorage.removeItem(`urm.table.${id}`);
    else localStorage.setItem(`urm.table.${id}`, JSON.stringify(hidden));
  } catch {
    // Private browsing or a full storage quota keeps the in-memory choice only.
  }
}

function columnMatches<T>(
  column: DataColumn<T>,
  item: T,
  filters: TableFilters,
  ignoredId?: string,
): boolean {
  if (column.id === ignoredId) return true;
  const filter = filters[column.id];
  if (filter === undefined || column.filter === undefined || column.getFilterValue === undefined) {
    return true;
  }
  return matchesTableFilter(column.getFilterValue(item), filter, column.filter.kind);
}

function facetOptions<T>(
  column: DataColumn<T>,
  columns: readonly DataColumn<T>[],
  data: readonly T[],
  filters: TableFilters,
  serverPaged: boolean,
): FilterOption[] {
  const declared = column.filter?.options;
  if (declared) return [...declared];
  const accessor = column.getFilterValue;
  // Загруженная серверная страница не описывает весь набор: фасет по ней соврёт.
  if (!accessor || serverPaged) return [];
  const seen = new Set<string>();
  for (const item of data) {
    if (!columns.every((other) => columnMatches(other, item, filters, column.id))) continue;
    for (const text of filterValueTexts(accessor(item))) seen.add(text);
  }
  return [...seen]
    .sort((left, right) => left.localeCompare(right))
    .map((value) => ({ value, label: value }));
}

function filterSummary<T>(column: DataColumn<T>, value: TableFilterValue): string {
  if (value.text !== undefined) return value.text;
  if (value.values !== undefined) {
    const labels = new Map(
      (column.filter?.options ?? []).map((option) => [option.value, option.label]),
    );
    return value.values.map((item) => labels.get(item) ?? item).join(', ');
  }
  const { from, to } = value;
  if (from !== undefined && to !== undefined) return `${from}–${to}`;
  if (from !== undefined) return `≥ ${from}`;
  if (to !== undefined) return `≤ ${to}`;
  return '';
}

/** Hidden preference wins over defaults; required columns never disappear. */
function visibleColumns<T>(
  columns: readonly DataColumn<T>[],
  activeIds: readonly string[],
  hidden: readonly string[],
): DataColumn<T>[] {
  return columns.filter(
    (column, index) =>
      index === 0 ||
      Boolean(column.required) ||
      activeIds.includes(column.id) ||
      !hidden.includes(column.id),
  );
}

/** A filter button exists only where the table can apply that filter itself. */
function canFilterColumn<T>(
  column: DataColumn<T>,
  filtering: boolean,
  externalPaged: boolean,
): boolean {
  if (!filtering || column.filter === undefined) return false;
  // Серверный список сопоставляет сам: удалённой колонке аксессор не нужен.
  if (!externalPaged && column.getFilterValue === undefined) return false;
  if (!externalPaged) return true;
  if (column.filter.kind !== 'select') return true;
  return (column.filter.options?.length ?? 0) > 0;
}

function ActiveFilterBar<T>({
  columns,
  filters,
  onChange,
  onReset,
}: Readonly<{
  columns: readonly DataColumn<T>[];
  filters: TableFilters;
  onChange: (id: string, next: TableFilterValue | undefined) => void;
  onReset: () => void;
}>) {
  const t = useText();
  return (
    <fieldset
      aria-label={t('activeFilters')}
      className="flex min-w-0 flex-wrap items-center gap-1.5"
    >
      {columns.map((column) => {
        const value = filters[column.id];
        if (value === undefined) return null;
        return (
          <span
            key={column.id}
            className="inline-flex min-h-7 min-w-0 max-w-full items-center gap-1 rounded-md border border-border bg-muted/40 pl-2 text-xs max-sm:min-h-11"
          >
            <span className="min-w-0 py-1 [overflow-wrap:anywhere]">
              <span className="text-foreground/80">{column.header}: </span>
              <span className="font-medium text-foreground">{filterSummary(column, value)}</span>
            </span>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              className="size-7 shrink-0 max-sm:size-11"
              aria-label={t('tableFilterRemove', { column: column.header })}
              onClick={() => {
                onChange(column.id, undefined);
              }}
            >
              <X className="size-3.5" aria-hidden="true" />
            </Button>
          </span>
        );
      })}
      <Button
        type="button"
        variant="ghost"
        size="xs"
        className="h-7 px-2 text-xs max-sm:min-h-11"
        onClick={onReset}
      >
        {t('resetFilters')}
      </Button>
    </fieldset>
  );
}

function FilterActions({
  onClear,
}: Readonly<{
  onClear: () => void;
}>) {
  const t = useText();
  return (
    <div className="mt-2 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2">
      <Button type="button" variant="ghost" size="xs" className="max-sm:min-h-11" onClick={onClear}>
        {t('tableFilterClear')}
      </Button>
      <Button type="submit" size="sm" className="h-7 px-3 text-xs max-sm:min-h-11">
        {t('tableFilterApply')}
      </Button>
    </div>
  );
}

interface FilterFormProps<T> {
  column: DataColumn<T>;
  value: TableFilterValue | undefined;
  onChange: (id: string, next: TableFilterValue | undefined) => void;
  onClose: () => void;
}

function TextFilterForm<T>({ column, value, onChange, onClose }: Readonly<FilterFormProps<T>>) {
  const t = useText();
  const [draft, setDraft] = useState(value?.text ?? '');
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        onChange(column.id, draft.trim() === '' ? undefined : { text: draft });
        onClose();
      }}
    >
      <label className="block space-y-1">
        <span className="text-xs text-foreground/80">{column.header}</span>
        <Input
          autoComplete="off"
          placeholder={t('tableFilterTextPlaceholder')}
          value={draft}
          onChange={(event) => {
            setDraft(event.target.value);
          }}
        />
      </label>
      <FilterActions
        onClear={() => {
          onChange(column.id, undefined);
          onClose();
        }}
      />
    </form>
  );
}

function RangeFilterForm<T>({ column, value, onChange, onClose }: Readonly<FilterFormProps<T>>) {
  const t = useText();
  const [from, setFrom] = useState(value?.from ?? '');
  const [to, setTo] = useState(value?.to ?? '');
  const date = column.filter?.kind === 'date';
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        // Native min/max already blocks the browser; this keeps the popup open
        // for environments that dispatch submit without interactive validation.
        if (!event.currentTarget.checkValidity()) return;
        onChange(column.id, {
          ...(from.trim() === '' ? {} : { from: from.trim() }),
          ...(to.trim() === '' ? {} : { to: to.trim() }),
        });
        onClose();
      }}
    >
      <fieldset className="space-y-2">
        <legend className="mb-1 text-xs text-foreground/80">{column.header}</legend>
        <div className="grid grid-cols-2 gap-2">
          <label className="block space-y-1">
            <span className="text-xs text-foreground/80">{t('tableFilterFrom')}</span>
            <Input
              autoFocus
              type={date ? 'date' : 'number'}
              inputMode={date ? undefined : 'decimal'}
              step={date ? undefined : 'any'}
              max={to.trim() === '' ? undefined : to}
              value={from}
              onChange={(event) => {
                setFrom(event.target.value);
              }}
            />
          </label>
          <label className="block space-y-1">
            <span className="text-xs text-foreground/80">{t('tableFilterTo')}</span>
            <Input
              type={date ? 'date' : 'number'}
              inputMode={date ? undefined : 'decimal'}
              step={date ? undefined : 'any'}
              min={from.trim() === '' ? undefined : from}
              value={to}
              onChange={(event) => {
                setTo(event.target.value);
              }}
            />
          </label>
        </div>
        {date ? <p className="text-xs text-foreground/80">{t('tableFilterUtcHint')}</p> : null}
      </fieldset>
      <FilterActions
        onClear={() => {
          onChange(column.id, undefined);
          onClose();
        }}
      />
    </form>
  );
}

function SelectFilterForm<T>({
  column,
  columns,
  data,
  filters,
  serverPaged,
  value,
  onChange,
  onClose,
}: Readonly<
  FilterFormProps<T> & {
    columns: readonly DataColumn<T>[];
    data: readonly T[];
    filters: TableFilters;
    serverPaged: boolean;
  }
>) {
  const t = useText();
  const searchInput = useRef<HTMLInputElement>(null);
  const [search, setSearch] = useState('');
  const [draft, setDraft] = useState<string[]>(value?.values ?? []);
  const options = facetOptions(column, columns, data, filters, serverPaged);
  const needle = search.trim().toLowerCase();
  const matchesSearch = (option: FilterOption) => option.label.toLowerCase().includes(needle);
  const shown = needle
    ? options.filter((option) => matchesSearch(option) || draft.includes(option.value))
    : options;
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        onChange(column.id, draft.length === 0 ? undefined : { values: draft });
        onClose();
      }}
    >
      <fieldset className="min-w-0">
        <legend className="mb-1 text-xs text-foreground/80">{column.header}</legend>
        {options.length > 8 ? (
          <label className="mb-2 block space-y-1">
            <span className="text-xs text-foreground/80">{t('tableFilterFindOption')}</span>
            <Input
              ref={searchInput}
              autoFocus
              className="h-8 text-sm"
              aria-label={t('tableFilterFindOption')}
              value={search}
              onChange={(event) => {
                setSearch(event.target.value);
              }}
            />
          </label>
        ) : null}
        <div className="max-h-64 space-y-0.5 overflow-y-auto">
          {shown.map((option) => {
            const checked = draft.includes(option.value);
            return (
              <label
                key={option.value}
                className="flex min-h-9 cursor-pointer items-start gap-2 rounded-sm px-1 py-2 text-sm hover:bg-accent/60 max-sm:min-h-11"
              >
                <Checkbox
                  className="mt-0.5 shrink-0"
                  checked={checked}
                  onCheckedChange={(next) => {
                    if (next !== true && !matchesSearch(option)) searchInput.current?.focus();
                    setDraft((previous) => {
                      if (next === true) {
                        return previous.includes(option.value)
                          ? previous
                          : [...previous, option.value];
                      }
                      return previous.filter((item) => item !== option.value);
                    });
                  }}
                />
                <span className="min-w-0 whitespace-normal [overflow-wrap:anywhere]">
                  {option.label}
                </span>
              </label>
            );
          })}
          {shown.length === 0 ? (
            <p className="px-1 py-2 text-xs text-foreground/80">
              {options.length === 0 ? t('tableFilterNoOptions') : t('tableFilterNoMatch')}
            </p>
          ) : null}
        </div>
      </fieldset>
      <FilterActions
        onClear={() => {
          onChange(column.id, undefined);
          onClose();
        }}
      />
    </form>
  );
}

function ColumnFilterPopover<T>({
  column,
  columns,
  data,
  filters,
  serverPaged,
  onChange,
}: Readonly<{
  column: DataColumn<T>;
  columns: readonly DataColumn<T>[];
  data: readonly T[];
  filters: TableFilters;
  serverPaged: boolean;
  onChange: (id: string, next: TableFilterValue | undefined) => void;
}>) {
  const t = useText();
  const [open, setOpen] = useState(false);
  const hintId = useId();
  const hint = column.filter?.hint;
  const value = filters[column.id];
  const kind = column.filter?.kind ?? 'text';
  const active = value !== undefined;
  const close = () => {
    setOpen(false);
  };
  let filterForm: ReactNode;
  if (kind === 'select') {
    filterForm = (
      <SelectFilterForm
        column={column}
        columns={columns}
        data={data}
        filters={filters}
        serverPaged={serverPaged}
        value={value}
        onChange={onChange}
        onClose={close}
      />
    );
  } else if (kind === 'text') {
    filterForm = (
      <TextFilterForm column={column} value={value} onChange={onChange} onClose={close} />
    );
  } else {
    filterForm = (
      <RangeFilterForm column={column} value={value} onChange={onChange} onClose={close} />
    );
  }
  return (
    <Popover open={open} onOpenChange={setOpen} modal={false}>
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon-xs"
          aria-label={t('tableFilterFor', { column: column.header })}
          aria-pressed={active}
          className={cn(
            'shrink-0 text-muted-foreground hover:text-foreground focus-visible:ring-2 max-sm:size-11',
            active && 'text-primary hover:text-primary',
          )}
        >
          <Filter className={cn('size-3.5', active && 'fill-current')} aria-hidden="true" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="start"
        aria-label={t('tableFilterFor', { column: column.header })}
        aria-describedby={hint ? hintId : undefined}
        className="w-64 max-w-[calc(100vw-1rem)] max-h-(--radix-popover-content-available-height) overflow-y-auto overscroll-contain p-3"
      >
        {hint ? (
          <p id={hintId} className="mb-2 text-xs text-foreground/80">
            {hint}
          </p>
        ) : null}
        {filterForm}
      </PopoverContent>
    </Popover>
  );
}

function ColumnsMenu<T>({
  columns,
  visible,
  hidden,
  activeIds,
  onChange,
  onReset,
}: Readonly<{
  columns: readonly DataColumn<T>[];
  visible: readonly DataColumn<T>[];
  hidden: readonly string[];
  activeIds: readonly string[];
  onChange: (hidden: string[]) => void;
  onReset: () => void;
}>) {
  const t = useText();
  const [search, setSearch] = useState('');
  return (
    <DropdownMenu
      modal={false}
      onOpenChange={(open) => {
        if (!open) setSearch('');
      }}
    >
      <DropdownMenuTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon-xs"
          aria-label={t('tableColumns')}
          title={t('tableColumns')}
          className="ml-auto shrink-0 text-muted-foreground hover:text-foreground max-sm:size-11"
        >
          <Settings2 className="size-4" aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="max-h-96 w-64 overflow-y-auto">
        <p className="px-2 py-1.5 text-xs text-foreground/80">
          {t('tableColumnCount', { visible: visible.length, total: columns.length })}
        </p>
        {columns.length > 8 ? (
          <label className="mb-2 block space-y-1 px-2">
            <span className="text-xs text-foreground/80">{t('tableColumnSearch')}</span>
            <Input
              className="h-8 text-sm"
              aria-label={t('tableColumnSearch')}
              value={search}
              onChange={(event) => {
                setSearch(event.target.value);
              }}
              onKeyDown={(event) => {
                event.stopPropagation();
              }}
            />
          </label>
        ) : null}
        {columns
          .filter((column) => column.header.toLowerCase().includes(search.toLowerCase()))
          .map((column) => {
            const filtered = activeIds.includes(column.id);
            return (
              <DropdownMenuCheckboxItem
                key={column.id}
                className="max-sm:min-h-11"
                aria-label={column.header}
                checked={visible.includes(column)}
                disabled={column === columns[0] || Boolean(column.required) || filtered}
                onSelect={(event) => {
                  event.preventDefault();
                }}
                onCheckedChange={(checked) => {
                  onChange(
                    checked ? hidden.filter((name) => name !== column.id) : [...hidden, column.id],
                  );
                }}
              >
                <span className="min-w-0 flex-1 truncate">{column.header}</span>
                {filtered ? (
                  <span aria-hidden="true" className="text-xs font-medium text-primary">
                    {t('tableFilterActive')}
                  </span>
                ) : null}
              </DropdownMenuCheckboxItem>
            );
          })}
        {activeIds.length > 0 ? (
          <p className="px-2 pt-1 text-xs text-foreground/80">{t('tableFilterKeepsVisible')}</p>
        ) : null}
        <DropdownMenuSeparator />
        <DropdownMenuItem className="max-sm:min-h-11" onSelect={onReset}>
          {t('tableResetColumns')}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function TableHead<T>({
  visible,
  columns,
  data,
  filters,
  filtering,
  externalPaged,
  showControls,
  lastColumn,
  hidden,
  activeIds,
  sorting,
  onColumnsChange,
  onColumnsReset,
  onFilterChange,
  onSort,
  selectionControl,
  widths,
  onWidthChange,
}: Readonly<{
  visible: readonly DataColumn<T>[];
  columns: readonly DataColumn<T>[];
  data: readonly T[];
  filters: TableFilters;
  filtering: boolean;
  externalPaged: boolean;
  showControls: boolean;
  lastColumn: DataColumn<T> | undefined;
  hidden: readonly string[];
  activeIds: readonly string[];
  sorting?: TableSort | undefined;
  onColumnsChange: (next: string[]) => void;
  onColumnsReset: () => void;
  onFilterChange: (columnId: string, next: TableFilterValue | undefined) => void;
  onSort?: ((columnId: string) => void) | undefined;
  selectionControl?: ReactNode;
  widths: Record<string, number>;
  onWidthChange: (id: string, width: number | null) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const drag = useRef<{ id: string; x: number; width: number; pointer: number } | null>(null);
  const startResize = (event: ReactPointerEvent<HTMLDivElement>, id: string) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = {
      id,
      x: event.clientX,
      width:
        event.currentTarget.parentElement?.getBoundingClientRect().width ?? DEFAULT_COLUMN_WIDTH,
      pointer: event.pointerId,
    };
  };
  return (
    <thead className="border-b border-border bg-muted">
      <tr>
        {visible.map((column, index) => {
          const direction = sorting?.columnId === column.id ? sorting.direction : undefined;
          const SortIcon =
            direction === 'ascending'
              ? ArrowUp
              : direction === 'descending'
                ? ArrowDown
                : ArrowDownUp;
          return (
            <th
              key={column.id}
              scope="col"
              data-column-id={column.id}
              aria-label={column.header}
              aria-sort={direction}
              className={cn(
                'sticky top-0 z-10 bg-muted px-3 py-1.5 pr-5 align-middle text-xs font-medium text-foreground/80',
                index === 0 && 'sm:left-0 sm:z-[11]',
                column.className,
              )}
            >
              <div
                className={cn(
                  'flex min-w-0 flex-wrap items-center gap-1',
                  column.className?.includes('text-right') && 'justify-end',
                )}
              >
                {index === 0 ? selectionControl : null}
                {onSort && column.getSortValue ? (
                  <Button
                    type="button"
                    variant="ghost"
                    size="xs"
                    aria-label={t('tableSortFor', { column: column.header })}
                    className={cn(
                      '-ml-1 min-w-0 justify-start gap-1 px-1 text-start focus-visible:ring-2 max-sm:min-h-11',
                      direction ? 'text-primary' : 'text-foreground/80',
                    )}
                    onClick={() => {
                      onSort(column.id);
                    }}
                  >
                    <span className="whitespace-normal [overflow-wrap:anywhere]">
                      {column.header}
                    </span>
                    <SortIcon className="size-3.5 shrink-0" aria-hidden="true" />
                  </Button>
                ) : (
                  <span className="truncate whitespace-nowrap">{column.header}</span>
                )}
                {canFilterColumn(column, filtering, externalPaged) ? (
                  <ColumnFilterPopover
                    column={column}
                    columns={columns}
                    data={data}
                    filters={filters}
                    serverPaged={externalPaged}
                    onChange={onFilterChange}
                  />
                ) : null}
                {showControls && column === lastColumn ? (
                  <ColumnsMenu
                    columns={columns}
                    visible={visible}
                    hidden={hidden}
                    activeIds={activeIds}
                    onChange={onColumnsChange}
                    onReset={onColumnsReset}
                  />
                ) : null}
              </div>
              <div
                role="separator"
                aria-label={
                  language === 'ru'
                    ? `Ширина колонки: ${column.header}`
                    : `Column width: ${column.header}`
                }
                aria-orientation="vertical"
                aria-valuemin={MIN_COLUMN_WIDTH}
                aria-valuemax={MAX_COLUMN_WIDTH}
                aria-valuenow={widths[column.id] ?? DEFAULT_COLUMN_WIDTH}
                tabIndex={0}
                title={
                  language === 'ru'
                    ? 'Перетащите или используйте стрелки; Home сбрасывает'
                    : 'Drag or use arrow keys; Home resets'
                }
                className="absolute inset-y-0 right-0 z-20 w-4 cursor-col-resize touch-none select-none after:absolute after:inset-y-2 after:right-0 after:w-px after:bg-input hover:after:w-0.5 hover:after:bg-primary focus-visible:outline-2 focus-visible:outline-ring"
                onPointerDown={(event) => {
                  startResize(event, column.id);
                }}
                onPointerMove={(event) => {
                  const current = drag.current;
                  if (current?.pointer === event.pointerId)
                    onWidthChange(current.id, current.width + event.clientX - current.x);
                }}
                onPointerUp={() => {
                  drag.current = null;
                }}
                onPointerCancel={() => {
                  drag.current = null;
                }}
                onDoubleClick={() => {
                  onWidthChange(column.id, null);
                }}
                onKeyDown={(event) => {
                  if (event.key === 'Home') onWidthChange(column.id, null);
                  else if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
                    const measured =
                      event.currentTarget.parentElement?.getBoundingClientRect().width;
                    const width =
                      measured === 0
                        ? (widths[column.id] ?? DEFAULT_COLUMN_WIDTH)
                        : (measured ?? widths[column.id] ?? DEFAULT_COLUMN_WIDTH);
                    onWidthChange(column.id, width + (event.key === 'ArrowRight' ? 10 : -10));
                  } else return;
                  event.preventDefault();
                }}
              />
            </th>
          );
        })}
      </tr>
    </thead>
  );
}

function TableBody<T>({
  rows,
  visible,
  rowKey,
  rowLabel,
  renderDetails,
  expanded,
  detailId,
  emptyState,
  onToggleRow,
  selection,
  selectedKeys,
  onSelect,
}: Readonly<{
  rows: readonly T[];
  visible: readonly DataColumn<T>[];
  rowKey: (item: T) => string;
  rowLabel?: ((item: T) => string) | undefined;
  renderDetails?: ((item: T) => ReactNode) | undefined;
  expanded: ReadonlySet<string>;
  detailId: string;
  emptyState?: ReactNode;
  onToggleRow: (key: string) => void;
  selection?: DataTableSelection<T> | false | undefined;
  selectedKeys: ReadonlySet<string>;
  onSelect: (key: string, checked: boolean) => void;
}>) {
  const t = useText();
  return (
    <tbody className="divide-y divide-border">
      {rows.map((item) => {
        const key = rowKey(item);
        const open = expanded.has(key);
        const details = `${detailId}-${encodeURIComponent(key)}`;
        return (
          <Fragment key={key}>
            <tr data-entity-id={key} className="transition-colors hover:bg-muted/30 sm:h-10">
              {visible.map((column, index) => (
                <td
                  key={column.id}
                  className={cn(
                    'px-3 py-1 align-middle [overflow-wrap:anywhere]',
                    index === 0 && 'sm:sticky sm:left-0 sm:z-[1] bg-card',
                    column.className,
                  )}
                >
                  {(renderDetails || selection) && index === 0 ? (
                    <div className="flex min-w-0 items-center gap-2">
                      {selection ? (
                        <Checkbox
                          aria-label={selection.label(item)}
                          checked={selectedKeys.has(key)}
                          disabled={!selection.eligible(item)}
                          className="focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
                          onCheckedChange={(checked) => {
                            onSelect(key, checked === true);
                          }}
                        />
                      ) : null}
                      {renderDetails ? (
                        <Button
                          variant="ghost"
                          size="icon"
                          className="-my-1 -ml-1 size-11 shrink-0 sm:size-8"
                          aria-label={t('accessDetails', { name: rowLabel?.(item) ?? key })}
                          aria-expanded={open}
                          aria-controls={details}
                          onClick={() => {
                            onToggleRow(key);
                          }}
                        >
                          <ChevronRight
                            className={cn(
                              'size-4 transition-transform motion-reduce:transition-none',
                              open && 'rotate-90',
                            )}
                            aria-hidden="true"
                          />
                        </Button>
                      ) : null}
                      <div className="min-w-0">{column.cell(item)}</div>
                    </div>
                  ) : (
                    column.cell(item)
                  )}
                </td>
              ))}
            </tr>
            {renderDetails ? (
              <tr id={details} hidden={!open}>
                <td colSpan={visible.length} className="bg-muted/15 px-4 py-3">
                  {open ? renderDetails(item) : null}
                </td>
              </tr>
            ) : null}
          </Fragment>
        );
      })}
      {!rows.length ? (
        <tr>
          <td colSpan={visible.length} className="px-3 py-8 text-center text-muted-foreground">
            {emptyState ?? t('tableEmpty')}
          </td>
        </tr>
      ) : null}
    </tbody>
  );
}

export interface DataTableSelection<T> {
  scope: string;
  eligible: (row: T) => boolean;
  label: (row: T) => string;
  actions: (rows: T[], clear: () => void) => ReactNode;
}

export function DataTable<T>({
  id,
  label,
  columns,
  data,
  rowKey,
  rowLabel,
  renderDetails,
  pagination,
  toolbar,
  showControls = true,
  emptyState,
  columnFilters,
  onColumnFiltersChange,
  selection: suppliedSelection,
}: Readonly<{
  id: string;
  label: string;
  columns: readonly DataColumn<T>[];
  data: readonly T[];
  rowKey: (item: T) => string;
  rowLabel?: (item: T) => string;
  renderDetails?: (item: T) => ReactNode;
  pagination?: DataTablePagination | false;
  toolbar?: ReactNode;
  showControls?: boolean;
  emptyState?: ReactNode;
  /**
   * Пара контролируемых фильтров для серверных списков и намеренно
   * контролируемых локальных. Без пары локальный список фильтрует сам.
   */
  columnFilters?: TableFilters;
  onColumnFiltersChange?: (next: TableFilters) => void;
  selection?: DataTableSelection<T> | false | undefined;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const detailId = useId();
  const viewport = useRef<HTMLFieldSetElement>(null);
  useLayoutEffect(() => {
    const element = viewport.current;
    const main = element?.closest('main');
    if (!element || !main || element.closest('details') || typeof ResizeObserver === 'undefined')
      return;

    const measure = () => {
      const top = element.getBoundingClientRect().top + main.scrollTop;
      const pager = element.nextElementSibling?.getBoundingClientRect().height ?? 0;
      const available = main.getBoundingClientRect().bottom - top - pager - 52;
      element.style.maxHeight = `max(16rem, ${String(available)}px)`;
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(main);

    if (element.parentElement) observer.observe(element.parentElement);
    window.addEventListener('resize', measure);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', measure);
    };
  });
  const selection: DataTableSelection<T> | undefined =
    suppliedSelection === false
      ? undefined
      : (suppliedSelection ??
        (rowLabel && showControls && data.length
          ? {
              scope: id,
              eligible: (row) => Boolean(rowLabel(row).trim()),
              label: (row) => t('resourceSelect', { name: rowLabel(row) }),
              actions: (selected) => (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    void Promise.resolve()
                      .then(() => navigator.clipboard.writeText(selected.map(rowLabel).join('\n')))
                      .then(
                        () => {
                          toast.success(language === 'ru' ? 'Скопировано' : 'Copied');
                        },
                        () => {
                          toast.error(
                            language === 'ru' ? 'Не удалось скопировать' : 'Could not copy',
                          );
                        },
                      );
                  }}
                >
                  {language === 'ru' ? 'Копировать выбранное' : 'Copy selected'}
                </Button>
              ),
            }
          : undefined));
  const [preferences, setPreferences] = useState(() => ({ id, hidden: storedColumns(id) }));
  const [widthPreferences, setWidthPreferences] = useState(() => ({
    id,
    widths: storedWidths(id),
  }));
  const widths = widthPreferences.id === id ? widthPreferences.widths : storedWidths(id);
  const [baseline, setBaseline] = useState<{ id: string; sizes: Record<string, number> } | null>(
    null,
  );
  const measuredWidths = baseline?.id === id ? baseline.sizes : undefined;
  const fixed = measuredWidths !== undefined && Object.keys(widths).length > 0;
  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element || typeof ResizeObserver === 'undefined') return;
    const update = () => {
      element.querySelectorAll('th[data-column-id]').forEach((header) => {
        const separator = header.querySelector('[role="separator"]');
        const width = header.getBoundingClientRect().width;
        if (width > 0) separator?.setAttribute('aria-valuenow', String(Math.round(width)));
      });
    };
    const observer = new ResizeObserver(() => {
      update();
      if (fixed || !Object.keys(widths).length || !element.clientWidth) return;
      const sizes: Record<string, number> = {};
      for (const header of element.querySelectorAll<HTMLTableCellElement>('th[data-column-id]')) {
        if (header.dataset.columnId)
          sizes[header.dataset.columnId] = header.getBoundingClientRect().width;
      }
      setBaseline({ id, sizes });
    });
    element.querySelectorAll('th[data-column-id]').forEach((header) => {
      observer.observe(header);
    });
    update();
    return () => {
      observer.disconnect();
    };
  });
  const changeWidth = (columnId: string, width: number | null) => {
    const next = Object.fromEntries(Object.entries(widths).filter(([key]) => key !== columnId));
    if (width !== null)
      next[columnId] = Math.round(Math.max(MIN_COLUMN_WIDTH, Math.min(MAX_COLUMN_WIDTH, width)));
    if (!Object.keys(next).length) setBaseline(null);
    setWidthPreferences({ id, widths: next });
    try {
      if (Object.keys(next).length)
        localStorage.setItem(`urm.table.widths.${id}`, JSON.stringify(next));
      else localStorage.removeItem(`urm.table.widths.${id}`);
    } catch {
      /* Storage is optional. */
    }
  };
  const [pageState, setPageState] = useState({ filterKey: '', page: 1 });
  const [pageSize, setPageSize] = useState(DEFAULT_PAGE_SIZE);
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [sorting, setSorting] = useState<TableSort>();
  const [localFilters, setLocalFilters] = useState<TableFilters>(() =>
    normalizeTableFilters(undefined),
  );
  const controlled = columnFilters !== undefined && onColumnFiltersChange !== undefined;
  const activeFilters = normalizeTableFilters(controlled ? columnFilters : localFilters);
  const filterKey = encodeTableFilters(activeFilters) ?? '';
  const activeIds = Object.keys(activeFilters);
  // Внешняя страница не описывает весь набор: фильтры работают только делегированно.
  const externalPaged = pagination !== undefined && pagination !== false;
  const filtering = showControls && (!externalPaged || controlled);
  const hidden =
    (preferences.id === id ? preferences.hidden : storedColumns(id)) ??
    columns.filter((column) => column.defaultHidden && !column.required).map((column) => column.id);
  const visible = visibleColumns(columns, activeIds, hidden);
  const lastColumn = visible.at(-1);
  // Локальный набор фильтруется до нарезки страницы; серверную страницу не трогаем.
  const localRows = visibleRows(data, columns, activeFilters, filtering, externalPaged);
  const sort = !externalPaged && showControls && sorting?.tableId === id ? sorting : undefined;
  const getSortValue = visible.find((column) => column.id === sort?.columnId)?.getSortValue;
  const rowsSource =
    sort && getSortValue
      ? sortedRows(localRows, getSortValue, sort.direction, language)
      : localRows;
  // Смена фильтра в локальном списке возвращает на первую страницу без эффекта.
  const page = pageState.filterKey === filterKey ? pageState.page : 1;
  const setPage = (next: number) => {
    setPageState({ filterKey, page: next });
  };
  const sortBy = (columnId: string) => {
    if (sort?.columnId !== columnId) {
      setSorting({ tableId: id, columnId, direction: 'ascending' });
    } else {
      setSorting(sort.direction === 'ascending' ? { ...sort, direction: 'descending' } : undefined);
    }
    setPage(1);
  };

  const changeFilters = (next: TableFilters) => {
    const normalized = normalizeTableFilters(next);
    if (controlled) onColumnFiltersChange(normalized);
    else setLocalFilters(normalized);
    // Локальная страница принадлежит таблице: новый фильтр начинает с первой.
    if (!externalPaged) {
      setPageState({ filterKey: encodeTableFilters(normalized) ?? '', page: 1 });
    }
  };

  const changeColumns = (next: string[]) => {
    if (sort && next.includes(sort.columnId)) setSorting(undefined);
    setPreferences({ id, hidden: next });
    persistColumns(id, next);
  };
  const resetColumns = () => {
    setSorting(undefined);
    setPreferences({ id, hidden: null });
    persistColumns(id, null);
    setWidthPreferences({ id, widths: {} });
    setBaseline(null);
    try {
      localStorage.removeItem(`urm.table.widths.${id}`);
    } catch {
      /* Storage is optional. */
    }
  };
  const toggleRow = (key: string) => {
    setExpanded((previous) => {
      const next = new Set(previous);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };
  const setColumnFilter = (columnId: string, next: TableFilterValue | undefined) => {
    const entries = Object.entries(activeFilters).filter(([key]) => key !== columnId);
    if (next !== undefined) entries.push([columnId, next]);
    changeFilters(Object.fromEntries(entries));
  };
  const totalPages = Math.max(1, Math.ceil(rowsSource.length / pageSize));
  const currentPage = Math.min(page, totalPages);
  const rows =
    pagination === undefined && showControls
      ? rowsSource.slice((currentPage - 1) * pageSize, currentPage * pageSize)
      : rowsSource;
  const eligibleRows = selection ? rows.filter(selection.eligible) : [];
  const selectionContext = JSON.stringify([
    id,
    selection?.scope,
    externalPaged ? pagination.page : currentPage,
    filterKey,
    rows.map(rowKey),
    eligibleRows.map(rowKey),
  ]);
  const [selectionState, setSelectionState] = useState<{
    context: string;
    keys: ReadonlySet<string>;
  }>(() => ({ context: selectionContext, keys: new Set() }));
  if (selectionState.context !== selectionContext) {
    setSelectionState({ context: selectionContext, keys: new Set() });
  }
  const selectedKeys =
    selectionState.context === selectionContext ? selectionState.keys : new Set<string>();
  const selectedRows = eligibleRows.filter((row) => selectedKeys.has(rowKey(row)));
  const clearSelection = () => {
    setSelectionState((previous) =>
      previous.context === selectionContext
        ? { context: selectionContext, keys: new Set() }
        : previous,
    );
  };
  const selectRow = (key: string, checked: boolean) => {
    setSelectionState((previous) => {
      const keys = new Set(previous.context === selectionContext ? previous.keys : []);
      if (checked) keys.add(key);
      else keys.delete(key);
      return { context: selectionContext, keys };
    });
  };
  const paging: DataTablePagination =
    pagination === false || pagination === undefined
      ? {
          page: currentPage,
          pageSize,
          total: rowsSource.length,
          onPageChange: setPage,
          onPageSizeChange: (size) => {
            setPageSize(size);
            setPage(1);
          },
        }
      : pagination;
  return (
    <div className="min-w-0 space-y-2" data-table={id}>
      {showControls && toolbar ? (
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">{toolbar}</div>
      ) : null}
      {filtering && activeIds.length > 0 ? (
        <ActiveFilterBar
          columns={columns}
          filters={activeFilters}
          onChange={setColumnFilter}
          onReset={() => {
            changeFilters(normalizeTableFilters(undefined));
          }}
        />
      ) : null}
      {selection && selectedRows.length > 0 ? (
        <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-md bg-muted px-3 py-2 text-sm [&>button]:text-xs sm:[&>button]:h-8">
          <span aria-live="polite" className="mr-1 tabular-nums">
            {t('resourceSelected', { count: selectedRows.length })}
          </span>
          {selection.actions(selectedRows, clearSelection)}
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="ml-auto"
            onClick={clearSelection}
          >
            {t('resourceClear')}
          </Button>
        </div>
      ) : null}
      <fieldset
        ref={viewport}
        aria-label={label}
        tabIndex={0}
        className="isolate max-h-[60dvh] min-w-0 max-w-full overflow-auto overscroll-contain rounded-md border border-border focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
      >
        <table
          className={cn(
            'border-collapse text-left text-sm',
            !fixed && showControls && '[&_th]:min-w-28',
            fixed &&
              '[&_td]:whitespace-normal [&_td]:wrap-anywhere [&_td_.whitespace-nowrap]:whitespace-normal [&_td_.flex]:flex-wrap',
          )}
          style={
            fixed
              ? {
                  tableLayout: 'fixed',
                  width: visible.reduce(
                    (sum, column) =>
                      sum +
                      (widths[column.id] ?? measuredWidths[column.id] ?? DEFAULT_COLUMN_WIDTH),
                    0,
                  ),
                }
              : { width: '100%' }
          }
        >
          {fixed ? (
            <colgroup>
              {visible.map((column) => (
                <col
                  key={column.id}
                  style={{
                    width: widths[column.id] ?? measuredWidths[column.id] ?? DEFAULT_COLUMN_WIDTH,
                  }}
                />
              ))}
            </colgroup>
          ) : null}
          <caption className="sr-only">{label}</caption>
          <TableHead
            visible={visible}
            columns={columns}
            data={data}
            filters={activeFilters}
            filtering={filtering}
            externalPaged={externalPaged}
            showControls={showControls}
            lastColumn={lastColumn}
            hidden={hidden}
            activeIds={activeIds}
            sorting={sort}
            widths={widths}
            onWidthChange={changeWidth}
            onColumnsChange={changeColumns}
            onColumnsReset={resetColumns}
            onFilterChange={setColumnFilter}
            onSort={!externalPaged && showControls ? sortBy : undefined}
            selectionControl={
              selection ? (
                <Checkbox
                  aria-label={language === 'ru' ? 'Выбрать все на странице' : 'Select all on page'}
                  checked={
                    selectedRows.length === 0
                      ? false
                      : selectedRows.length === eligibleRows.length
                        ? true
                        : 'indeterminate'
                  }
                  disabled={eligibleRows.length === 0}
                  className="relative mr-1 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring data-[state=indeterminate]:bg-primary data-[state=indeterminate]:text-primary-foreground data-[state=indeterminate]:after:absolute data-[state=indeterminate]:after:inset-x-1 data-[state=indeterminate]:after:top-1/2 data-[state=indeterminate]:after:h-0.5 data-[state=indeterminate]:after:-translate-y-1/2 data-[state=indeterminate]:after:bg-current data-[state=indeterminate]:[&_svg]:hidden"
                  onCheckedChange={(checked) => {
                    setSelectionState({
                      context: selectionContext,
                      keys: new Set(checked === true ? eligibleRows.map(rowKey) : []),
                    });
                  }}
                />
              ) : null
            }
          />
          <TableBody
            rows={rows}
            visible={visible}
            rowKey={rowKey}
            rowLabel={rowLabel}
            renderDetails={renderDetails}
            expanded={expanded}
            detailId={detailId}
            emptyState={
              emptyState ?? (filtering && activeIds.length ? t('tableFilterNoMatch') : undefined)
            }
            onToggleRow={toggleRow}
            selection={selection}
            selectedKeys={selectedKeys}
            onSelect={selectRow}
          />
        </table>
      </fieldset>
      {showControls && pagination !== false && paging.total > 0 ? (
        <ListPagination
          {...paging}
          totalPages={Math.max(1, Math.ceil(paging.total / paging.pageSize))}
          onChange={paging.onPageChange}
        />
      ) : null}
    </div>
  );
}

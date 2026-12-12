import { pageFromSearch, pageSizeFromSearch } from '@/lib/pagination';

/**
 * Единственный владелец значений фильтров таблиц: форма ключа, нормализация,
 * канонический обмен через URL и сравнение со значением ячейки.
 *
 * Ключ колонки - идентификатор поля фильтра. Пустые значения не создают ключ,
 * поэтому «активный фильтр» в интерфейсе всегда означает реальное ограничение.
 */

/** Один фильтр колонки. Вид колонки задаёт, какие поля участвуют. */
export interface TableFilterValue {
  text?: string;
  values?: string[];
  from?: string;
  to?: string;
}

export type TableFilters = Record<string, TableFilterValue>;

export type TableFilterKind = 'text' | 'select' | 'date' | 'number';

/** Значение, которое колонка отдаёт для фильтра: ячейка или набор ячеек. */
export type TableFilterAccessorValue =
  string | number | boolean | readonly (string | number | boolean)[] | null | undefined;

/** Имя параметра URL, в котором живёт значение encodeTableFilters. */
const TABLE_FILTERS_PARAM = 'filters';

const MAX_KEYS = 50;
const MAX_VALUES = 100;
const MAX_TEXT = 200;
const ISO_DAY = /^(\d{4})-(\d{2})-(\d{2})$/;

function emptyFilters(): TableFilters {
  return {};
}

/**
 * Ключ приходит из URL, поэтому пишется собственным свойством: иначе ключ
 * вроде __proto__ подменил бы прототип вместо значения фильтра.
 */
function defineFilter(filters: TableFilters, id: string, value: TableFilterValue) {
  Object.defineProperty(filters, id, {
    value,
    enumerable: true,
    configurable: true,
    writable: true,
  });
}

function boundedText(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const text = value.trim().slice(0, MAX_TEXT);
  return text === '' ? undefined : text;
}

/** Порядок по коду символа: одна и та же строка URL на любой машине. */
function compareText(left: string, right: string): number {
  if (left === right) return 0;
  return left < right ? -1 : 1;
}

function normalizedValues(value: unknown): string[] | undefined {
  if (!Array.isArray(value)) return undefined;
  const unique = new Set<string>();
  for (const item of value.slice(0, MAX_VALUES)) {
    const text = boundedText(item);
    if (text !== undefined) unique.add(text);
  }
  if (unique.size === 0) return undefined;
  return [...unique].sort(compareText);
}

/** Отбрасывает пустые поля и ключи; порядок ключей и значений детерминирован. */
export function normalizeTableFilters(filters: TableFilters | null | undefined): TableFilters {
  const normalized = emptyFilters();
  if (!filters || typeof filters !== 'object') return normalized;
  for (const id of Object.keys(filters).sort(compareText).slice(0, MAX_KEYS)) {
    const value: TableFilterValue | undefined = filters[id];
    if (!value || typeof value !== 'object') continue;
    const text = boundedText(value.text);
    const values = normalizedValues(value.values);
    const from = boundedText(value.from);
    const to = boundedText(value.to);
    if (text === undefined && values === undefined && from === undefined && to === undefined) {
      continue;
    }
    defineFilter(normalized, id, {
      ...(text === undefined ? {} : { text }),
      ...(values === undefined ? {} : { values }),
      ...(from === undefined ? {} : { from }),
      ...(to === undefined ? {} : { to }),
    });
  }
  return normalized;
}

/** Каноническая строка для URL; отсутствие фильтров - undefined, а не "{}". */
export function encodeTableFilters(filters: TableFilters): string | undefined {
  const normalized = normalizeTableFilters(filters);
  return Object.keys(normalized).length === 0 ? undefined : JSON.stringify(normalized);
}

function payloadOf(search: unknown): unknown {
  let raw: string | null | undefined;
  if (search instanceof URLSearchParams) raw = search.get(TABLE_FILTERS_PARAM);
  else if (typeof search === 'string') {
    raw = search.startsWith('?') ? new URLSearchParams(search).get(TABLE_FILTERS_PARAM) : search;
  }
  if (!raw) return undefined;
  try {
    return JSON.parse(raw) as unknown;
  } catch {
    return undefined;
  }
}

/**
 * Читает сохранённое значение URL. Принимает строку encodeTableFilters,
 * строку запроса с параметром filters или URLSearchParams. Любой мусор,
 * превышение границ и неизвестные поля дают пустой или урезанный фильтр.
 */
export function parseTableFilters(search: unknown): TableFilters {
  const payload = payloadOf(search);
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) return emptyFilters();
  const record = payload as Record<string, unknown>;
  const filters = emptyFilters();
  for (const id of Object.keys(record).slice(0, MAX_KEYS)) {
    const entry = record[id];
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) continue;
    const value = entry as Record<string, unknown>;
    defineFilter(filters, id, {
      ...(typeof value.text === 'string' ? { text: value.text } : {}),
      ...(Array.isArray(value.values)
        ? { values: value.values.filter((item): item is string => typeof item === 'string') }
        : {}),
      ...(typeof value.from === 'string' ? { from: value.from } : {}),
      ...(typeof value.to === 'string' ? { to: value.to } : {}),
    });
  }
  return normalizeTableFilters(filters);
}

/** Значения ячейки как строки: скаляр или набор. */
export function filterValueTexts(value: TableFilterAccessorValue): string[] {
  if (value === null || value === undefined) return [];
  const list = typeof value === 'object' ? value : [value];
  return list.map(String);
}

function isIsoDay(text: string): boolean {
  const match = ISO_DAY.exec(text);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const date = new Date(Date.UTC(year, month - 1, day));
  return (
    date.getUTCFullYear() === year && date.getUTCMonth() === month - 1 && date.getUTCDate() === day
  );
}

function calendarDay(text: string): string | undefined {
  if (isIsoDay(text)) return text;
  const date = new Date(text);
  if (Number.isNaN(date.getTime())) return undefined;
  const month = String(date.getUTCMonth() + 1).padStart(2, '0');
  const day = String(date.getUTCDate()).padStart(2, '0');
  return `${String(date.getUTCFullYear())}-${month}-${day}`;
}

/**
 * Сравнение значения ячейки с фильтром. Текст - вхождение без учета регистра,
 * select - совпадение любого значения, дата - включающий диапазон YYYY-MM-DD
 * по календарному дню UTC, число - включающий конечный диапазон. Неизвестный
 * или испорченный фильтр ничего не пропускает, а не притворяется пустым.
 */
export function matchesTableFilter(
  value: TableFilterAccessorValue,
  filter: TableFilterValue,
  kind: TableFilterKind,
): boolean {
  if (kind === 'text') {
    if (filter.text === undefined) return true;
    const needle = filter.text.toLowerCase();
    return filterValueTexts(value).some((text) => text.toLowerCase().includes(needle));
  }
  if (kind === 'select') {
    if (filter.values === undefined || filter.values.length === 0) return true;
    const selected = new Set(filter.values);
    return filterValueTexts(value).some((text) => selected.has(text));
  }
  if (kind === 'date') {
    return matchesDateFilter(value, filter);
  }
  const from = filter.from === undefined ? undefined : Number(filter.from);
  const to = filter.to === undefined ? undefined : Number(filter.to);
  if (filter.from === undefined && filter.to === undefined) return true;
  if (
    (filter.from !== undefined && (from === undefined || !Number.isFinite(from))) ||
    (filter.to !== undefined && (to === undefined || !Number.isFinite(to)))
  ) {
    return false;
  }
  return filterValueTexts(value).some((text) => {
    const number = Number(text);
    if (!Number.isFinite(number)) return false;
    return (from === undefined || number >= from) && (to === undefined || number <= to);
  });
}

function matchesDateFilter(value: TableFilterAccessorValue, filter: TableFilterValue): boolean {
  const from = filter.from;
  const to = filter.to;
  if (from === undefined && to === undefined) return true;
  if ((from !== undefined && !isIsoDay(from)) || (to !== undefined && !isIsoDay(to))) {
    return false;
  }
  return filterValueTexts(value).some((text) => {
    const day = calendarDay(text);
    if (day === undefined) return false;
    return (from === undefined || day >= from) && (to === undefined || day <= to);
  });
}

/** DataTable props for a server-paged list whose state lives in route search. */
export function serverTableState<
  T extends {
    filters?: string | undefined;
    page?: number | undefined;
    pageSize?: number | undefined;
  },
>(
  search: T,
  navigate: (options: { search: T }) => Promise<unknown>,
  page: Readonly<{ page: number; pageSize: number; total: number }>,
) {
  return {
    columnFilters: parseTableFilters(search.filters),
    onColumnFiltersChange: (next: TableFilters) => {
      void navigate({ search: { ...search, filters: encodeTableFilters(next), page: undefined } });
    },
    pagination: {
      page: page.page,
      pageSize: page.pageSize,
      total: page.total,
      onPageChange: (next: number) => {
        void navigate({ search: { ...search, page: next } });
      },
      onPageSizeChange: (size: number) => {
        void navigate({ search: { ...search, page: undefined, pageSize: size } });
      },
    },
  };
}

/** Канонические page/pageSize/filters для validateSearch табличной страницы. */
export function canonicalTableSearch(search: {
  page?: unknown;
  pageSize?: unknown;
  filters?: unknown;
}) {
  return {
    page: pageFromSearch(search.page),
    pageSize: pageSizeFromSearch(search.pageSize),
    filters: encodeTableFilters(parseTableFilters(search.filters)),
  };
}

export function validateTableSearch(search: Record<string, unknown>): {
  page?: number | undefined;
  pageSize?: number | undefined;
  filters?: string | undefined;
} {
  return canonicalTableSearch(search);
}

/** Controlled column-filter props for a server-paged list held in route search. */
export function serverColumnFilters<
  T extends { filters?: string | undefined; page?: number | undefined },
>(search: T, navigate: (options: { search: T }) => Promise<unknown>) {
  return {
    columnFilters: parseTableFilters(search.filters),
    onColumnFiltersChange: (next: TableFilters) => {
      void navigate({ search: { ...search, filters: encodeTableFilters(next), page: undefined } });
    },
  };
}

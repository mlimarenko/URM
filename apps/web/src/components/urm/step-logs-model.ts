import type { RunStepLogItem, RunStepLogPage } from '@/api';
import type { Tone } from './primitives';

export type LogLevelFilter = 'all' | 'warnings' | 'errors';
export type LogConnection =
  'connecting' | 'connected' | 'error' | 'paused' | 'finished' | 'notStarted';

/** Накопленный лог одной попытки шага вместе с курсором опроса. */
export type StepLogCleanup = Pick<RunStepLogPage, 'log_cleaned_at' | 'output_cleaned_at'>;

export interface StepLogState extends StepLogCleanup {
  rows: RunStepLogItem[];
  /** Курсор `after`: наибольший полученный seq, `null` до первой страницы. */
  cursor: number | null;
  /** Последняя страница не сообщила строк за курсором. */
  exhausted: boolean;
  /** Пустых опросов после завершения шага: последняя пачка может опоздать. */
  terminalPolls: number;
}

export const LOG_PAGE_LIMIT = 200;
/** Столько пустых опросов после завершения шага: последняя пачка может опоздать. */
const TERMINAL_POLL_GRACE = 2;
export const LOG_POLL_MS = 2000;

export function initialStepLog(): StepLogState {
  return {
    rows: [],
    cursor: null,
    exhausted: false,
    terminalPolls: 0,
    log_cleaned_at: null,
    output_cleaned_at: null,
  };
}

/** Удаление необратимо: запоздавшая страница не сбрасывает уже полученный marker. */
export function mergeLogCleanup(state: StepLogCleanup, page?: StepLogCleanup): StepLogCleanup {
  return {
    log_cleaned_at: state.log_cleaned_at ?? page?.log_cleaned_at ?? null,
    output_cleaned_at: state.output_cleaned_at ?? page?.output_cleaned_at ?? null,
  };
}

export function logStreamsCleaned(cleanup: StepLogCleanup): boolean {
  return cleanup.log_cleaned_at !== null && cleanup.output_cleaned_at !== null;
}

export function retainedLogRows(rows: RunStepLogItem[], cleanup: StepLogCleanup): RunStepLogItem[] {
  const retained = rows.filter((row) => {
    if (row.stream === 'log') return cleanup.log_cleaned_at === null;
    if (row.stream === 'stdout' || row.stream === 'stderr')
      return cleanup.output_cleaned_at === null;
    return true;
  });
  return retained.length === rows.length ? rows : retained;
}

/** Сервер возвращает курсор и для последней, и для пустой страницы. */
export function nextLogCursor(page: RunStepLogPage, current: number | null): number | null {
  if (logStreamsCleaned(page)) return null;
  if (page.next_after === null) return current;
  return current === null ? page.next_after : Math.max(page.next_after, current);
}

/** Лог исчерпан и завершившийся шаг опрошен ещё раз — опрос пора прекратить. */
export function logDrained(state: StepLogState, terminal: boolean): boolean {
  return terminal && state.exhausted && state.terminalPolls >= TERMINAL_POLL_GRACE;
}

/**
 * Вливает одну страницу в накопленный лог: строки с уже виденным seq
 * отбрасываются (переподключение повторяет страницу), порядок — по seq.
 * Возвращает прежнее состояние, если страница ничего не изменила.
 */
export function mergeLogPage(
  state: StepLogState,
  page: RunStepLogPage,
  terminal: boolean,
): StepLogState {
  if (logStreamsCleaned(state)) return state;
  const cleanup = mergeLogCleanup(state, page);
  if (logStreamsCleaned(cleanup)) {
    return {
      rows: [],
      cursor: null,
      exhausted: true,
      terminalPolls: TERMINAL_POLL_GRACE,
      ...cleanup,
    };
  }
  const retained = retainedLogRows(state.rows, cleanup);
  const seen = new Set(retained.map((row) => row.seq));
  const fresh = retainedLogRows(page.items, cleanup).filter((row) => !seen.has(row.seq));
  const rows = fresh.length ? [...retained, ...fresh].sort((a, b) => a.seq - b.seq) : retained;
  const cursor = nextLogCursor(page, state.cursor);
  const exhausted = !page.has_more;
  const terminalPolls =
    terminal && exhausted ? Math.min(state.terminalPolls + 1, TERMINAL_POLL_GRACE) : 0;
  if (
    rows === state.rows &&
    cursor === state.cursor &&
    exhausted === state.exhausted &&
    terminalPolls === state.terminalPolls &&
    cleanup.log_cleaned_at === state.log_cleaned_at &&
    cleanup.output_cleaned_at === state.output_cleaned_at
  )
    return state;
  return { rows, cursor, exhausted, terminalPolls, ...cleanup };
}

export function logLevelTone(level: string): Tone {
  if (level === 'error') return 'danger';
  if (level === 'warning') return 'warn';
  return 'neutral';
}

function matchesLogLevel(level: string, filter: LogLevelFilter): boolean {
  if (filter === 'warnings') return level === 'warning';
  if (filter === 'errors') return level === 'error';
  return true;
}

/** Фильтр по уровню и поиск по тексту загруженных строк (без учёта регистра). */
export function filterStepLog(
  rows: readonly RunStepLogItem[],
  filter: LogLevelFilter,
  query: string,
): RunStepLogItem[] {
  const needle = query.trim().toLowerCase();
  return rows.filter(
    (row) =>
      matchesLogLevel(row.level, filter) &&
      (needle === '' ||
        [row.message, row.stream, row.tool, row.provider].some((value) =>
          value?.toLowerCase().includes(needle),
        )),
  );
}

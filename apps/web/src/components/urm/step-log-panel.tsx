import { useEffect, useReducer, useRef, useState, type ReactNode, type RefObject } from 'react';
import { useQuery, type UseQueryResult } from '@tanstack/react-query';
import { Pause, Play, Search } from 'lucide-react';
import { api, ApiError, type RunStep, type RunStepLogItem, type RunStepLogPage } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { useText, type MessageKey } from '@/i18n/messages';
import { formatDateTime } from '@/lib/format';
import { ListTabs } from './list-controls';
import { Mono, Pill, type Tone } from './primitives';
import { ErrorState, SkeletonRows } from './states';
import {
  LOG_PAGE_LIMIT,
  LOG_POLL_MS,
  filterStepLog,
  initialStepLog,
  logDrained,
  logStreamsCleaned,
  logLevelTone,
  mergeLogCleanup,
  mergeLogPage,
  nextLogCursor,
  retainedLogRows,
  type LogConnection,
  type LogLevelFilter,
  type StepLogCleanup,
  type StepLogState,
} from './step-logs-model';

const CONNECTION_TONE: Record<LogConnection, Tone> = {
  connecting: 'brand',
  connected: 'ok',
  notStarted: 'unknown',
  error: 'danger',
  paused: 'warn',
  finished: 'ok',
};

const CONNECTION_LABEL: Record<LogConnection, MessageKey> = {
  connecting: 'stepLogsConnecting',
  connected: 'stepLogsConnected',
  notStarted: 'stepLogsPending',
  error: 'stepLogsError',
  paused: 'stepLogsPaused',
  finished: 'stepLogsFinished',
};

const ROW_TEXT_TONE: Partial<Record<Tone, string>> = {
  danger: 'text-danger',
  warn: 'text-warn',
  neutral: 'text-muted-foreground',
  ok: 'text-ok',
  brand: 'text-primary',
  unknown: 'text-unknown',
};

interface LogAction {
  page: RunStepLogPage;
  terminal: boolean;
}

function logReducer(state: StepLogState, action: LogAction): StepLogState {
  return mergeLogPage(state, action.page, action.terminal);
}

export interface StepLogPanelProps {
  runId: string;
  stepId: string;
  /** Показываемая попытка; по умолчанию — текущая попытка шага. */
  attempt: number;
  stepStatus: RunStep['status'];
  terminal: boolean;
}

function LogBody({
  planned,
  query,
  retainedError,
  cleanup,
  total,
  rows,
  listRef,
}: Readonly<{
  planned: boolean;
  query: UseQueryResult<RunStepLogPage>;
  retainedError: boolean;
  cleanup: StepLogCleanup;
  total: number;
  rows: RunStepLogItem[];
  listRef: RefObject<HTMLDivElement | null>;
}>) {
  const t = useText();
  if (logStreamsCleaned(cleanup)) return <LogCleanupNotice cleanup={cleanup} />;
  if (planned) return <PanelMessage>{t('stepLogsNotStarted')}</PanelMessage>;
  if (query.isError && !retainedError)
    return <ErrorState compact error={query.error} onRetry={query.refetch} />;
  if (query.isPending || (!query.isFetchedAfterMount && !total)) return <SkeletonRows rows={3} />;
  const partiallyCleaned = cleanup.log_cleaned_at !== null || cleanup.output_cleaned_at !== null;
  let content: ReactNode;
  if (!total) {
    content = partiallyCleaned ? null : <PanelMessage>{t('stepLogsEmpty')}</PanelMessage>;
  } else if (!rows.length) {
    content = <PanelMessage>{t('stepLogsNoMatch')}</PanelMessage>;
  } else {
    content = (
      <div ref={listRef} className="max-h-72 overflow-auto scrollbar-thin" data-testid="log-rows">
        {rows.map((row) => (
          <LogRow key={row.seq} row={row} />
        ))}
      </div>
    );
  }
  return (
    <>
      <LogCleanupNotice cleanup={cleanup} />
      {content}
    </>
  );
}

function cleanedStreamKey(cleanup: StepLogCleanup): MessageKey | null {
  if (logStreamsCleaned(cleanup)) return 'stepLogsAllStreamsCleaned';
  if (cleanup.log_cleaned_at !== null) return 'stepLogsLogStreamCleaned';
  if (cleanup.output_cleaned_at !== null) return 'stepLogsOutputStreamsCleaned';
  return null;
}

function LogCleanupNotice({ cleanup }: Readonly<{ cleanup: StepLogCleanup }>) {
  const t = useText();
  const key = cleanedStreamKey(cleanup);
  return key ? (
    <output className="block px-3 py-4 text-xs text-muted-foreground">{t(key)}</output>
  ) : null;
}

/**
 * Лог одной попытки шага: опрос курсором через React Query, догрузка страниц,
 * дедупликация по seq, фильтр по уровню и поиск по загруженному тексту.
 * Activity при сворачивании шага отключает эффекты и опрос, сохраняя поиск,
 * фильтры и прочитанные строки до повторного раскрытия.
 */
export function StepLogPanel({
  runId,
  stepId,
  attempt,
  stepStatus,
  terminal,
}: Readonly<StepLogPanelProps>) {
  const t = useText();
  const [paused, setPaused] = useState(false);
  const [level, setLevel] = useState<LogLevelFilter>('all');
  const [search, setSearch] = useState('');
  const [state, dispatch] = useReducer(logReducer, undefined, initialStepLog);
  const cursor = useRef<number | null>(null);
  const lastUpdated = useRef(0);
  const listRef = useRef<HTMLDivElement>(null);

  const planned = stepStatus === 'planned';
  const drained = logDrained(state, terminal);

  const query = useQuery({
    queryKey: ['run-step-logs', runId, stepId, attempt],
    queryFn: ({ signal }) =>
      api.getRunStepLogs(
        runId,
        stepId,
        {
          attempt,
          limit: LOG_PAGE_LIMIT,
          ...(cursor.current === null ? {} : { after: cursor.current }),
        },
        signal,
      ),
    enabled: !paused && !planned && !logStreamsCleaned(state),
    retry: false,
    refetchInterval: () =>
      !paused && !planned && !drained && !logStreamsCleaned(state) ? LOG_POLL_MS : false,
  });
  const { data: page, dataUpdatedAt, refetch } = query;
  const cleanup = mergeLogCleanup(state, query.isFetchedAfterMount ? page : undefined);
  const cleaned = logStreamsCleaned(cleanup);

  useEffect(() => {
    if (!page || !query.isFetchedAfterMount || dataUpdatedAt === lastUpdated.current) return;
    lastUpdated.current = dataUpdatedAt;
    const observedCleanup = mergeLogCleanup(state, page);
    cursor.current = nextLogCursor({ ...page, ...observedCleanup }, cursor.current);
    dispatch({ page, terminal });
    if (page.has_more && !logStreamsCleaned(observedCleanup)) void refetch();
  }, [page, dataUpdatedAt, refetch, terminal, query.isFetchedAfterMount, state]);

  const retained = retainedLogRows(state.rows, cleanup);
  const rows = filterStepLog(retained, level, search);
  useEffect(() => {
    if (!paused && listRef.current) listRef.current.scrollTop = listRef.current.scrollHeight;
  }, [rows.length, paused]);

  let connection: LogConnection = query.isFetchedAfterMount ? 'connected' : 'connecting';
  if (planned) connection = 'notStarted';
  else if (paused) connection = 'paused';
  else if (query.isError) connection = 'error';
  else if (drained || cleaned) connection = 'finished';

  const levelItems: { value: LogLevelFilter; label: string }[] = [
    { value: 'all', label: t('stepLogsLevelAll') },
    { value: 'warnings', label: t('stepLogsLevelWarnings') },
    { value: 'errors', label: t('stepLogsLevelErrors') },
  ];

  // Ошибка обновления не уничтожает уже прочитанный журнал. Отказ в доступе
  // скрывает его немедленно, даже если строки остались в локальном состоянии.
  const accessDenied = query.error instanceof ApiError && [401, 403].includes(query.error.status);
  const retainedError = query.isError && retained.length > 0 && !accessDenied;

  return (
    <div
      className="@container mt-2 min-w-0 rounded-md border border-border bg-muted/20"
      data-testid="step-log-panel"
    >
      <div className="flex flex-wrap items-center gap-2 border-b border-border px-2 py-2">
        <h3 className="text-sm font-semibold text-foreground">{t('stepLogsTitle')}</h3>
        <Pill tone={CONNECTION_TONE[connection]} pulse={connection === 'connected'}>
          {t(CONNECTION_LABEL[connection])}
        </Pill>
        <div className="flex w-full min-w-0 items-center gap-2 @xl:ml-auto @xl:w-auto">
          <div className="relative min-w-0 flex-1">
            <Search className="pointer-events-none absolute top-2.5 left-2 size-3.5 text-muted-foreground" />
            <Input
              value={search}
              onChange={(event) => {
                setSearch(event.target.value);
              }}
              aria-label={t('stepLogsSearchLabel')}
              placeholder={t('stepLogsSearchPlaceholder')}
              className="h-8 w-full pl-7 @xl:w-52"
            />
          </div>
          <Button
            type="button"
            size="sm"
            variant={paused ? 'secondary' : 'outline'}
            aria-pressed={paused}
            disabled={planned || drained || cleaned}
            className="shrink-0"
            onClick={() => {
              setPaused((value) => !value);
            }}
          >
            {paused ? <Play /> : <Pause />}
            {paused ? t('stepLogsResume') : t('stepLogsPause')}
          </Button>
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-x-2 border-b border-border px-2 py-1.5">
        <ListTabs
          value={level}
          onChange={setLevel}
          items={levelItems}
          ariaLabel={t('stepLogsLevelLabel')}
          className="mb-0 max-w-full flex-wrap"
        />
        <Mono className="ml-auto">
          {t('stepLogsCount', {
            shown: String(accessDenied || cleaned ? 0 : rows.length),
            total: String(accessDenied || cleaned ? 0 : retained.length),
          })}
        </Mono>
      </div>
      {retainedError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 border-b border-border px-2 py-2"
        >
          <p className="text-xs text-muted-foreground">{t('stepLogsRetryHint')}</p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => {
              void refetch();
            }}
          >
            {t('retry')}
          </Button>
        </div>
      ) : null}
      <LogBody
        planned={planned}
        query={query}
        retainedError={retainedError}
        cleanup={cleanup}
        total={retained.length}
        rows={rows}
        listRef={listRef}
      />
    </div>
  );
}

function PanelMessage({ children }: Readonly<{ children: string }>) {
  return <p className="px-3 py-4 text-sm text-muted-foreground">{children}</p>;
}

function LogRow({ row }: Readonly<{ row: RunStepLogItem }>) {
  const t = useText();
  const label = t(logLabel(row.level));
  return (
    <div className="grid grid-cols-1 gap-x-2 gap-y-1 border-b border-border/50 px-3 py-2 font-mono text-sm leading-6 last:border-0 @xl:grid-cols-[18rem_minmax(0,1fr)]">
      <div className="flex flex-wrap gap-x-2">
        <time className="text-muted-foreground" dateTime={row.at}>
          {formatDateTime(row.at)}
        </time>
        <span className={ROW_TEXT_TONE[logLevelTone(row.level)]}>{label}</span>
        {row.stream !== 'log' ? <span>{row.stream}</span> : null}
        {row.tool ? <span className="min-w-0 break-all">{row.tool}</span> : null}
        {row.provider ? (
          <span className="min-w-0 break-all text-muted-foreground">{row.provider}</span>
        ) : null}
      </div>
      <span className="min-w-0 break-words whitespace-pre-wrap text-foreground/85">
        {row.message}
      </span>
    </div>
  );
}

function logLabel(level: string): MessageKey {
  if (level === 'error') return 'stepLogsFailure';
  if (level === 'warning') return 'stepLogsWarning';
  return 'stepLogsInfo';
}

import type { AccessGrantReportItem, RunStatus, RunSummary } from '@/api';

const DAY_MS = 86_400_000;

/** How many runs the dashboard requests; the page size bounds window honesty. */
export const RUN_FEED_LIMIT = 40;

/** Only failed runs that began during the observed past day count as recent. */
export function failedLastDay(runs: readonly RunSummary[], observedAt: number): RunSummary[] {
  return runs.filter((run) => {
    const age = observedAt - new Date(run.started_at).getTime();
    return run.status === 'failed' && age >= 0 && age < DAY_MS;
  });
}

type FailureScope = 'day' | 'page' | 'unknown';

/** What a known run window covers: the full day or only the latest page. */
type RunCoverage = Readonly<{ scope: 'day' | 'page'; sample: number }>;

export interface FailureWindow {
  scope: FailureScope;
  count: number;
  runs: RunSummary[];
  /** Runs actually inspected; the page size when the day window is not covered. */
  sampleSize: number;
}

/**
 * Failures over exactly one stated window. The fetched page covers the last
 * 24 h when it returned fewer runs than the limit (no run was cut off) or when
 * its oldest run reaches back past the boundary. Otherwise the count is only
 * honest for the page itself, and the caller must say "last N runs". A missing
 * observation instant yields `unknown` — never a zero that reads as "all clear".
 */
export function failuresInWindow(
  runs: readonly RunSummary[],
  observedAt: number,
  limit: number,
): FailureWindow {
  if (!Number.isFinite(observedAt) || observedAt <= 0) {
    return { scope: 'unknown', count: 0, runs: [], sampleSize: runs.length };
  }
  const failures = failedLastDay(runs, observedAt);
  const reachesBeyondDay = runs.some((run) => {
    const age = observedAt - new Date(run.started_at).getTime();
    return Number.isFinite(age) && age >= DAY_MS;
  });
  return {
    scope: runs.length < limit || reachesBeyondDay ? 'day' : 'page',
    count: failures.length,
    runs: failures,
    sampleSize: runs.length,
  };
}

export type RiskKind =
  'grant-overdue' | 'grant-approaching' | 'dead-accounts' | 'failed-runs' | 'clear' | 'unknown';

export interface PrimaryRisk {
  kind: RiskKind;
  /** Present for grant risks. */
  grant?: AccessGrantReportItem;
  /** Present for count risks. */
  count?: number;
  /** For run-based statements: which window the numbers cover. */
  runs?: RunCoverage;
}

export interface RiskSignals {
  /** `audit.read`: without it access risk cannot be assessed at all. */
  accessReadable: boolean;
  accessPending: boolean;
  accessFailed: boolean;
  /**
   * Items of the `state=overdue` and `state=approaching` reports. The class
   * comes from the report that returned the item, not from its `state` field.
   */
  overdueGrants: readonly AccessGrantReportItem[];
  approachingGrants: readonly AccessGrantReportItem[];
  /** `runs.read`: without it run failures cannot be assessed. */
  runsReadable: boolean;
  runFailures: readonly RunSummary[];
  /** `null` when the window is unknown: then no statement about runs is made. */
  runCoverage: RunCoverage | null;
  /** `null` when unknown or not readable — never coerced to zero. */
  deadAccounts: number | null;
}

function expiryMillis(grant: AccessGrantReportItem): number {
  // Отчёт выбирает доступы по сроку, поэтому null здесь не встречается; на
  // случай будущего изменения такой доступ уходит в конец, а не в 1970.
  return grant.expires_at ? new Date(grant.expires_at).getTime() : Number.POSITIVE_INFINITY;
}

function byExpiry(a: AccessGrantReportItem, b: AccessGrantReportItem): number {
  return expiryMillis(a) - expiryMillis(b);
}

/**
 * One risk for the overview card, chosen in priority order over the available
 * signals: overdue-but-present grants > approaching expiries > inactive
 * accounts > failed runs > a calm "clear". `clear` requires every axis to be
 * known and empty; an unavailable axis yields `unknown`, never a false all
 * clear or a red alarm without a concrete cause.
 */
export function selectPrimaryRisk(signals: RiskSignals): PrimaryRisk {
  const accessKnown = signals.accessReadable && !signals.accessPending && !signals.accessFailed;
  if (accessKnown) {
    const overdue = [...signals.overdueGrants].sort(byExpiry);
    if (overdue[0]) return { kind: 'grant-overdue', grant: overdue[0] };
    const approaching = [...signals.approachingGrants].sort((a, b) => {
      const failedFirst = Number(b.apply_state === 'failed') - Number(a.apply_state === 'failed');
      return failedFirst !== 0 ? failedFirst : byExpiry(a, b);
    });
    if (approaching[0]) return { kind: 'grant-approaching', grant: approaching[0] };
  }
  if (signals.deadAccounts !== null && signals.deadAccounts > 0) {
    return { kind: 'dead-accounts', count: signals.deadAccounts };
  }
  const coverage = signals.runsReadable ? signals.runCoverage : null;
  if (coverage && signals.runFailures.length > 0) {
    return { kind: 'failed-runs', count: signals.runFailures.length, runs: coverage };
  }
  // «Рисков нет» говорим только когда каждая ось известна; окно запусков
  // уходит в текст, чтобы «за сутки» не утверждалось по неполной странице.
  if (accessKnown && signals.deadAccounts !== null && coverage) {
    return { kind: 'clear', runs: coverage };
  }
  return { kind: 'unknown' };
}

export interface RunFeedGroup {
  workflowType: string;
  status: RunStatus;
  count: number;
  /** Newest run of the group; owns the link and the status pill. */
  latest: RunSummary;
  runs: RunSummary[];
  /** Distinct object labels, first appearance order. */
  objects: string[];
}

/**
 * Collapses consecutive runs of the same kind and status into one feed row,
 * so a repetitive sync stream does not hide the rest of the activity. Equal
 * runs separated by another event stay separate.
 */
export function groupRunFeed(runs: readonly RunSummary[]): RunFeedGroup[] {
  const groups: RunFeedGroup[] = [];
  for (const run of runs) {
    const label = run.template_name ?? run.source_name;
    const last = groups.at(-1);
    if (last?.workflowType === run.workflow_type && last.status === run.status) {
      last.runs.push(run);
      last.count += 1;
      if (label && !last.objects.includes(label)) last.objects.push(label);
      continue;
    }
    groups.push({
      workflowType: run.workflow_type,
      status: run.status,
      count: 1,
      latest: run,
      runs: [run],
      objects: label ? [label] : [],
    });
  }
  return groups;
}

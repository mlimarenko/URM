import { describe, expect, it } from 'vitest';
import type { RunStepLogItem, RunStepLogPage } from '@/api';
import {
  filterStepLog,
  initialStepLog,
  logDrained,
  logStreamsCleaned,
  logLevelTone,
  mergeLogPage,
  nextLogCursor,
  type StepLogState,
} from './step-logs-model';

function row(seq: number, message: string, level = 'info'): RunStepLogItem {
  return { seq, at: `2026-09-29T10:00:0${String(seq)}Z`, level, message, stream: 'log' };
}

function page(items: RunStepLogItem[], overrides: Partial<RunStepLogPage> = {}): RunStepLogPage {
  return {
    items,
    has_more: false,
    next_after: items.at(-1)?.seq ?? null,
    attempt: 1,
    log_cleaned_at: null,
    output_cleaned_at: null,
    ...overrides,
  };
}

describe('step log cursor and merge', () => {
  it('deduplicates replayed rows by seq and keeps ascending order', () => {
    const first = mergeLogPage(initialStepLog(), page([row(1, 'a'), row(2, 'b')]), false);
    const second = mergeLogPage(
      first,
      page([row(2, 'b'), row(3, 'c')], { has_more: true, next_after: 3 }),
      false,
    );
    expect(second.rows.map((item) => item.seq)).toEqual([1, 2, 3]);
    expect(second.cursor).toBe(3);
    expect(second.exhausted).toBe(false);
  });

  it('keeps the last seq as cursor when the server reports exhaustion', () => {
    const state = mergeLogPage(initialStepLog(), page([row(1, 'a'), row(2, 'b')]), false);
    expect(state.cursor).toBe(2);
    expect(state.exhausted).toBe(true);
    expect(nextLogCursor(page([]), 2)).toBe(2);
  });

  it('uses the server cursor', () => {
    expect(nextLogCursor(page([row(5, 'a')], { has_more: true, next_after: 9 }), 1)).toBe(9);
    expect(nextLogCursor(page([row(5, 'a')]), 1)).toBe(5);
  });

  it('counts exhausted polls only once the step is terminal', () => {
    const running = mergeLogPage(initialStepLog(), page([]), false);
    expect(running.terminalPolls).toBe(0);
    const terminal = mergeLogPage(initialStepLog(), page([]), true);
    expect(terminal.terminalPolls).toBe(1);
    expect(logDrained(terminal, true)).toBe(false);
    const drained = mergeLogPage(terminal, page([]), true);
    expect(drained.terminalPolls).toBe(2);
    expect(logDrained(drained, true)).toBe(true);
    expect(logDrained(drained, false)).toBe(false);
  });

  it('returns the previous state when a page changes nothing', () => {
    const state: StepLogState = {
      rows: [row(1, 'a')],
      cursor: 1,
      exhausted: true,
      terminalPolls: 0,
      log_cleaned_at: null,
      output_cleaned_at: null,
    };
    expect(mergeLogPage(state, page([row(1, 'a')]), false)).toBe(state);
  });

  it('erases accumulated rows and cursor permanently when cleanup is observed', () => {
    const before = mergeLogPage(initialStepLog(), page([row(1, 'retained')]), false);
    const removed = page([], {
      log_cleaned_at: '2026-10-07T12:00:00Z',
      output_cleaned_at: '2026-10-07T12:00:00Z',
    });
    const after = mergeLogPage(before, removed, true);
    expect(after.rows).toEqual([]);
    expect(after.cursor).toBeNull();
    expect(logStreamsCleaned(after)).toBe(true);
    expect(logDrained(after, true)).toBe(true);
    expect(nextLogCursor(removed, 1)).toBeNull();
    expect(mergeLogPage(after, page([row(2, 'stale response')]), true)).toBe(after);
  });

  it.each([
    ['log-only', '2026-11-04T17:00:00Z', null, [2, 3]],
    ['output-only', null, '2026-11-04T17:00:00Z', [1, 4]],
    ['all streams', '2026-11-04T17:00:00Z', '2026-11-04T17:01:00Z', []],
  ] as const)(
    'removes only %s streams from accumulated state and stale refetches',
    (_name, logAt, outputAt, kept) => {
      const original = [
        row(1, 'log first'),
        { ...row(2, 'stdout kept'), stream: 'stdout' },
        { ...row(3, 'stderr kept'), stream: 'stderr' },
        row(4, 'log last'),
      ];
      const before = mergeLogPage(initialStepLog(), page(original), false);
      const removed = page([], { log_cleaned_at: logAt, output_cleaned_at: outputAt });
      const after = mergeLogPage(before, removed, true);
      expect(after.rows.map((item) => item.seq)).toEqual(kept);
      expect(after.cursor).toBe(kept.length ? 4 : null);
      const repeated = mergeLogPage(after, removed, true);
      expect(repeated.rows).toEqual(after.rows);
      const stale = mergeLogPage(repeated, page(original), true);
      expect(stale.rows.map((item) => item.seq)).toEqual(kept);
      expect(stale.log_cleaned_at).toBe(logAt);
      expect(stale.output_cleaned_at).toBe(outputAt);
    },
  );

  it('combines separate class removals without requiring payload cleanup', () => {
    const before = mergeLogPage(
      initialStepLog(),
      page([row(1, 'log'), { ...row(2, 'output'), stream: 'stdout' }]),
      false,
    );
    const logsRemoved = mergeLogPage(
      before,
      page([], { log_cleaned_at: '2026-11-04T17:00:00Z' }),
      true,
    );
    const bothRemoved = mergeLogPage(
      logsRemoved,
      page([], { output_cleaned_at: '2026-11-04T17:01:00Z' }),
      true,
    );
    expect(bothRemoved.rows).toEqual([]);
    expect(bothRemoved.cursor).toBeNull();
    expect(logStreamsCleaned(bothRemoved)).toBe(true);
  });
});

describe('step log level filter and search', () => {
  const rows = [
    row(1, 'connected to directory', 'info'),
    row(2, 'half of the replicas lag behind', 'warning'),
    row(3, 'write failed: timeout', 'error'),
  ];

  it('classifies severity for the level tabs', () => {
    expect(logLevelTone('warning')).toBe('warn');
    expect(logLevelTone('error')).toBe('danger');
    expect(logLevelTone('info')).toBe('neutral');
  });

  it('filters by level and searches loaded text case-insensitively', () => {
    expect(filterStepLog(rows, 'errors', '').map((item) => item.seq)).toEqual([3]);
    expect(filterStepLog(rows, 'warnings', '').map((item) => item.seq)).toEqual([2]);
    expect(filterStepLog(rows, 'all', 'REPLICAS').map((item) => item.seq)).toEqual([2]);
    expect(filterStepLog(rows, 'errors', 'directory')).toEqual([]);
  });
});

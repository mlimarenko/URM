import { describe, expect, it } from 'vitest';
import type { AccessGrantReportItem, RunStatus, RunSummary } from '@/api';
import { NOTICE_POLICY } from '@/test/access-fixtures';
import {
  failedLastDay,
  failuresInWindow,
  groupRunFeed,
  selectPrimaryRisk,
  type RiskSignals,
} from './dashboard-metrics';

const DAY = 86_400_000;

function run(overrides: Partial<RunSummary> & { id: string; status: RunStatus }): RunSummary {
  return {
    workflow_type: 'urm.sync-source',
    template_name: null,
    template_revision: null,
    schedule_id: null,
    is_dry_run: false,
    source_id: 's1',
    source_name: 'piping-ldap',
    started_at: '2030-01-02T11:00:00Z',
    finished_at: null,
    error: null,
    payload_cleaned_at: null,
    payload_cleanup_available: false,
    payload_cleanup_unavailable_reason: 'running',
    cancel_requested_at: null,
    cancel_requested_by: null,
    temporal_workflow_id: 'w',
    temporal_run_id: 'r',
    template_run_request_id: null,
    ...overrides,
  };
}

function grant(overrides: Partial<AccessGrantReportItem>): AccessGrantReportItem {
  return {
    id: 'g1',
    person_id: 'p1',
    person_name: 'Person',
    account_id: 'a1',
    account_external_id: '550e8400-e29b-41d4-a716-446655440001',
    account_locator_dn: 'uid=login,dc=example',
    login: 'login',
    group_id: 'grp',
    group_external_id: '550e8400-e29b-41d4-a716-446655440002',
    group_locator_dn: 'CN=Admins,dc=example',
    source_id: 's1',
    source_name: 'piping-ldap',
    granted_at: '2030-01-01T00:00:00Z',
    expires_at: '2030-02-01T00:00:00Z',
    notice_policy: NOTICE_POLICY,
    state: 'approaching',
    apply_state: 'applied',
    applied_at: null,
    apply_error: null,
    revoked_at: null,
    revoke_reason: null,
    membership_removed_at: null,
    remove_error: null,
    ...overrides,
  };
}

const knownSignals: RiskSignals = {
  accessReadable: true,
  accessPending: false,
  accessFailed: false,
  overdueGrants: [],
  approachingGrants: [],
  runsReadable: true,
  runFailures: [],
  runCoverage: { scope: 'day', sample: 12 },
  deadAccounts: 0,
};

describe('failed runs in the last day', () => {
  it('never counts a future timestamp as a past failure', () => {
    const now = Date.parse('2030-01-02T12:00:00Z');
    const runs = [
      { id: 'recent', status: 'failed', started_at: '2030-01-02T11:00:00Z' },
      { id: 'future', status: 'failed', started_at: '2030-01-02T13:00:00Z' },
      { id: 'old', status: 'failed', started_at: '2030-01-01T11:00:00Z' },
      { id: 'healthy', status: 'succeeded', started_at: '2030-01-02T11:00:00Z' },
    ] as RunSummary[];
    expect(failedLastDay(runs, now).map((r) => r.id)).toEqual(['recent']);
  });
});

describe('failure window honesty', () => {
  const now = Date.parse('2030-01-02T12:00:00Z');

  it('claims the 24h window when the page is shorter than the limit', () => {
    const runs = [
      run({ id: 'a', status: 'succeeded', started_at: '2030-01-02T11:00:00Z' }),
      run({ id: 'b', status: 'failed', started_at: '2030-01-02T10:00:00Z' }),
    ];
    const result = failuresInWindow(runs, now, 40);
    expect(result.scope).toBe('day');
    expect(result.count).toBe(1);
  });

  it('claims the 24h window when a full page reaches back past the boundary', () => {
    const runs = [
      run({ id: 'a', status: 'failed', started_at: '2030-01-02T11:00:00Z' }),
      run({ id: 'b', status: 'succeeded', started_at: '2030-01-01T12:00:00Z' }),
    ];
    const result = failuresInWindow(runs, now, 2);
    expect(result.scope).toBe('day');
  });

  it('falls back to the page window when a full page never reaches 24h back', () => {
    const runs = [
      run({ id: 'a', status: 'failed', started_at: '2030-01-02T11:00:00Z' }),
      run({ id: 'b', status: 'failed', started_at: '2030-01-02T10:00:00Z' }),
    ];
    const result = failuresInWindow(runs, now, 2);
    expect(result.scope).toBe('page');
    expect(result.sampleSize).toBe(2);
  });

  it('treats the exact day boundary as covered but not as a failure', () => {
    const runs = [
      run({ id: 'old', status: 'failed', started_at: new Date(now - DAY).toISOString() }),
    ];
    const result = failuresInWindow(runs, now, 40);
    expect(result.scope).toBe('day');
    expect(result.count).toBe(0);
  });

  it('is unknown without a valid observation instant', () => {
    const runs = [run({ id: 'a', status: 'failed' })];
    expect(failuresInWindow(runs, 0, 40).scope).toBe('unknown');
  });
});

describe('primary risk selection', () => {
  it('prefers an overdue grant over every lower signal', () => {
    const risk = selectPrimaryRisk({
      ...knownSignals,
      approachingGrants: [grant({ id: 'ap', state: 'approaching' })],
      overdueGrants: [grant({ id: 'ov', state: 'overdue' })],
      deadAccounts: 3,
      runFailures: [run({ id: 'f1', status: 'failed' })],
    });
    expect(risk.kind).toBe('grant-overdue');
    expect(risk.grant?.id).toBe('ov');
  });

  it('prefers an approaching grant over dead accounts and failures', () => {
    const risk = selectPrimaryRisk({
      ...knownSignals,
      // The report class wins over a live grant's own `state`.
      approachingGrants: [grant({ id: 'ap', state: 'active' })],
      deadAccounts: 3,
      runFailures: [run({ id: 'f1', status: 'failed' })],
    });
    expect(risk.kind).toBe('grant-approaching');
  });

  it('puts a failed directory write ahead of a merely sooner expiry', () => {
    const risk = selectPrimaryRisk({
      ...knownSignals,
      approachingGrants: [
        grant({ id: 'soon', state: 'approaching', expires_at: '2030-01-05T00:00:00Z' }),
        grant({
          id: 'failed',
          state: 'approaching',
          apply_state: 'failed',
          expires_at: '2030-03-01T00:00:00Z',
        }),
      ],
    });
    expect(risk.kind).toBe('grant-approaching');
    expect(risk.grant?.id).toBe('failed');
  });

  it('makes dead accounts the main risk when no grant is at risk', () => {
    const risk = selectPrimaryRisk({
      ...knownSignals,
      deadAccounts: 3,
      runFailures: [run({ id: 'f1', status: 'failed' })],
    });
    expect(risk.kind).toBe('dead-accounts');
    expect(risk.count).toBe(3);
  });

  it('falls back to failed runs when there is no access risk and no dead account', () => {
    const risk = selectPrimaryRisk({
      ...knownSignals,
      deadAccounts: 0,
      runFailures: [run({ id: 'f1', status: 'failed' }), run({ id: 'f2', status: 'failed' })],
    });
    expect(risk.kind).toBe('failed-runs');
    expect(risk.count).toBe(2);
  });

  it('keeps the window of a partial run page instead of claiming a full day', () => {
    const page = { scope: 'page', sample: 40 } as const;
    const failed = selectPrimaryRisk({
      ...knownSignals,
      deadAccounts: 0,
      runCoverage: page,
      runFailures: [run({ id: 'f1', status: 'failed' })],
    });
    expect(failed).toMatchObject({ kind: 'failed-runs', runs: page });
    expect(selectPrimaryRisk({ ...knownSignals, runCoverage: page })).toMatchObject({
      kind: 'clear',
      runs: page,
    });
  });

  it('makes no run statement while the run window is unknown', () => {
    expect(
      selectPrimaryRisk({
        ...knownSignals,
        runCoverage: null,
        runFailures: [run({ id: 'f1', status: 'failed' })],
      }).kind,
    ).toBe('unknown');
  });

  it('reports clear only when every axis is known and empty', () => {
    expect(selectPrimaryRisk(knownSignals).kind).toBe('clear');
  });

  it('never reports clear while an axis is unknown', () => {
    expect(selectPrimaryRisk({ ...knownSignals, deadAccounts: null }).kind).toBe('unknown');
    expect(selectPrimaryRisk({ ...knownSignals, accessReadable: false }).kind).toBe('unknown');
    expect(
      selectPrimaryRisk({
        ...knownSignals,
        accessReadable: false,
        accessPending: true,
      }).kind,
    ).toBe('unknown');
  });

  it('never reports clear when the access report failed and nothing else is concrete', () => {
    expect(
      selectPrimaryRisk({
        ...knownSignals,
        accessReadable: true,
        accessFailed: true,
      }).kind,
    ).toBe('unknown');
  });

  it('still surfaces a concrete dead-account risk while access data is unavailable', () => {
    const risk = selectPrimaryRisk({
      ...knownSignals,
      accessReadable: false,
      deadAccounts: 3,
    });
    expect(risk.kind).toBe('dead-accounts');
  });
});

describe('recent feed grouping', () => {
  it('collapses consecutive identical routine events with a count and distinct objects', () => {
    const runs = [
      run({ id: '1', status: 'succeeded', source_name: 'piping-ldap' }),
      run({ id: '2', status: 'succeeded', source_name: 'piping-mail' }),
      run({ id: '3', status: 'succeeded', source_name: 'piping-ldap' }),
      run({ id: '4', status: 'failed', workflow_type: 'urm.grant-lifecycle', source_name: null }),
    ];
    const groups = groupRunFeed(runs);
    expect(groups).toHaveLength(2);
    expect(groups[0]?.count).toBe(3);
    expect(groups[0]?.latest.id).toBe('1');
    expect(groups[0]?.objects).toEqual(['piping-ldap', 'piping-mail']);
    expect(groups[1]?.count).toBe(1);
    expect(groups[1]?.status).toBe('failed');
  });

  it('never merges across a different status or kind', () => {
    const runs = [
      run({ id: '1', status: 'succeeded' }),
      run({ id: '2', status: 'failed' }),
      run({ id: '3', status: 'failed', workflow_type: 'urm.grant-lifecycle' }),
      run({ id: '4', status: 'failed' }),
    ];
    expect(groupRunFeed(runs).map((g) => g.count)).toEqual([1, 1, 1, 1]);
  });

  it('only merges adjacent runs, not equal runs separated by another event', () => {
    const runs = [
      run({ id: '1', status: 'succeeded' }),
      run({ id: '2', status: 'failed' }),
      run({ id: '3', status: 'succeeded' }),
    ];
    expect(groupRunFeed(runs).map((g) => g.count)).toEqual([1, 1, 1]);
  });

  it('keeps the newest run of a group as its representative', () => {
    const runs = [
      run({ id: 'new', status: 'succeeded', started_at: '2030-01-02T11:00:00Z' }),
      run({ id: 'old', status: 'succeeded', started_at: '2030-01-02T09:00:00Z' }),
    ];
    expect(groupRunFeed(runs)[0]?.latest.id).toBe('new');
  });
});

import { describe, expect, it } from 'vitest';
import type { RunStep } from '@/api';
import { runGraphStatuses, stepAttemptSelection } from './run-timeline-model';

const SNAPSHOT: RunStep = {
  id: 'be3832ce-040b-41eb-8b42-767b24c0d4b6',
  node_id: 'node-id',
  phase: 'execution',
  form_wait_id: null,
  attempts: [],
  name: 'run-id:node-id',
  status: 'succeeded',
  attempt: 1,
  max_attempts: 3,
  started_at: '2026-10-01T09:00:00Z',
  finished_at: '2026-10-01T09:00:01Z',
  detail: null,
  inputs: null,
  outputs: null,
};

describe('stepAttemptSelection', () => {
  it('rejects an ordinal from a malformed response without a recorded attempt', () => {
    expect(stepAttemptSelection(SNAPSHOT, null)).toEqual({ ordinals: [], attempt: null });
  });
  const recorded: RunStep = {
    ...SNAPSHOT,
    attempt: 3,
    attempts: [1, 3].map((attempt) => ({
      id: `attempt-${attempt.toString()}`,
      attempt,
      max_attempts: 5,
      status: 'succeeded',
      started_at: SNAPSHOT.started_at,
      finished_at: SNAPSHOT.finished_at,
      detail: null,
      inputs: null,
      outputs: null,
    })),
  };

  it.each([
    [null, 3],
    [1, 1],
    [2, 3],
  ])('uses only recorded attempts for override %s', (override, expected) => {
    expect(stepAttemptSelection(recorded, override)).toEqual({
      ordinals: [1, 3],
      attempt: expected,
    });
  });

  it('ignores an override when a malformed response has no attempt rows', () => {
    expect(stepAttemptSelection(SNAPSHOT, 1)).toEqual({
      ordinals: [],
      attempt: null,
    });
  });

  it('selects a recorded row when a malformed summary counter disagrees', () => {
    expect(stepAttemptSelection({ ...recorded, attempt: 2 }, null)).toEqual({
      ordinals: [1, 3],
      attempt: 3,
    });
  });
});

describe('runGraphStatuses', () => {
  it('addresses the canvas by opaque node id, not the step display label', () => {
    const step: RunStep = {
      ...SNAPSHOT,
      id: 'be3832ce-040b-41eb-8b42-767b24c0d4b6',
      node_id: 'node-id',
      phase: 'execution',
      attempts: [],
    };
    expect(runGraphStatuses([step])).toEqual({ 'node-id': 'succeeded' });
  });

  it('does not let compensation overwrite execution', () => {
    const execution: RunStep = {
      ...SNAPSHOT,
      id: 'be3832ce-040b-41eb-8b42-767b24c0d4b6',
      node_id: 'x:undo',
      phase: 'execution',
      attempts: [],
    };
    const compensation: RunStep = {
      ...execution,
      id: 'f9cad202-51e3-44d6-bf3d-3d19c18b0c83',
      phase: 'compensation',
      status: 'failed' as const,
    };
    expect(runGraphStatuses([execution, compensation])).toEqual({
      'x:undo': 'succeeded',
    });
  });
});

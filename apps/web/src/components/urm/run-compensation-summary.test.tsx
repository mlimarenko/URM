import { screen } from '@testing-library/react';
import { beforeEach, expect, it } from 'vitest';
import type { RunStep } from '@/api';
import { renderWithProviders } from '@/test/render';
import { compensationSummary, type CompensationSummary } from './run-compensation-model';
import { RunCompensationSummary } from './run-compensation-summary';

function step(
  overrides: Pick<RunStep, 'id' | 'node_id' | 'phase' | 'status'> & Partial<RunStep>,
): RunStep {
  return {
    name: overrides.node_id,
    form_wait_id: null,
    attempt: 1,
    max_attempts: 1,
    started_at: '2026-10-01T09:00:00Z',
    finished_at: '2026-10-01T09:00:01Z',
    detail: null,
    inputs: null,
    outputs: null,
    attempts: [],
    ...overrides,
  };
}

const executedGrant = step({
  id: 's-grant',
  node_id: 'grant-access',
  phase: 'execution',
  status: 'succeeded',
});
const executedMail = step({
  id: 's-mail',
  node_id: 'send-mail',
  phase: 'execution',
  status: 'succeeded',
});
const executedAudit = step({
  id: 's-audit',
  node_id: 'write-audit',
  phase: 'execution',
  status: 'succeeded',
});
const failedCreate = step({
  id: 's-create',
  node_id: 'create-user',
  phase: 'execution',
  status: 'failed',
  detail: 'Действие не завершилось: ExecutableIdentityMismatch',
});
const undoneGrant = step({
  id: 'c-grant',
  node_id: 'grant-access',
  phase: 'compensation',
  status: 'succeeded',
  detail: 'членство удалено',
});
const undoneMail = step({
  id: 'c-mail',
  node_id: 'send-mail',
  phase: 'compensation',
  status: 'failed',
  detail: 'Действие не завершилось: CompensationUnavailable',
});
const failedUndoCreate = step({
  id: 'c-create',
  node_id: 'create-user',
  phase: 'compensation',
  status: 'failed',
  detail: 'Действие не завершилось: CompensationUnavailable',
});
const restoredUndoCreate = step({
  id: 'c-create',
  node_id: 'create-user',
  phase: 'compensation',
  status: 'succeeded',
  detail: 'учётная запись удалена',
});
const unfinishedReplication = step({
  id: 's-replication',
  node_id: 'wait-replication',
  phase: 'execution',
  status: 'running',
  finished_at: null,
});

beforeEach(() => {
  localStorage.setItem('urm.language', 'ru');
});

function renderSummary(
  summary: CompensationSummary,
  runStatus: 'running' | 'succeeded' | 'failed' | 'canceled' = 'canceled',
) {
  return renderWithProviders(<RunCompensationSummary summary={summary} runStatus={runStatus} />, {
    withSession: false,
  });
}

it('reports only journal-backed outcomes for executed actions', () => {
  const summary = compensationSummary(
    [executedGrant, executedMail, executedAudit, failedCreate, undoneGrant, undoneMail],
    'canceled',
  );

  expect(summary.entries).toEqual([
    {
      nodeId: 'grant-access',
      name: 'grant-access',
      outcome: 'restored',
      reason: null,
      detail: null,
    },
    {
      nodeId: 'send-mail',
      name: 'send-mail',
      outcome: 'failed',
      reason: 'compensation-failed',
      detail: 'Действие не завершилось: CompensationUnavailable',
    },
    {
      nodeId: 'write-audit',
      name: 'write-audit',
      outcome: 'unconfirmed',
      reason: 'no-compensation',
      detail: null,
    },
    {
      nodeId: 'create-user',
      name: 'create-user',
      outcome: 'unconfirmed',
      reason: 'execution-failed',
      detail: null,
    },
  ]);
  expect(summary.restored).toBe(1);
  expect(summary.failed).toBe(1);
  expect(summary.unconfirmed).toBe(2);
  expect(summary.entries).toHaveLength(4);
});

it('shows an unfinished compensation record as unconfirmed instead of success', () => {
  const summary = compensationSummary(
    [
      executedGrant,
      step({
        id: 'c-grant',
        node_id: 'grant-access',
        phase: 'compensation',
        status: 'running',
        finished_at: null,
      }),
    ],
    'canceled',
  );
  expect(summary.entries).toEqual([
    {
      nodeId: 'grant-access',
      name: 'grant-access',
      outcome: 'unconfirmed',
      reason: 'compensation-pending',
      detail: null,
    },
  ]);
});

it('keeps a compensation record without an execution row visible', () => {
  const summary = compensationSummary([undoneGrant], 'canceled');
  expect(summary.entries).toEqual([
    {
      nodeId: 'grant-access',
      name: 'grant-access',
      outcome: 'restored',
      reason: null,
      detail: null,
    },
  ]);
});

it('produces the same summary on a repeated read of the same journal', () => {
  const journal = [executedGrant, executedMail, undoneGrant, undoneMail];
  expect(compensationSummary(journal, 'canceled')).toEqual(
    compensationSummary(journal, 'canceled'),
  );
});

it('renders counts, recorded failure detail and unconfirmed reasons', () => {
  renderSummary(
    compensationSummary(
      [executedGrant, executedMail, executedAudit, undoneGrant, undoneMail],
      'canceled',
    ),
  );

  expect(screen.getByRole('heading', { name: 'Результаты компенсации' })).toBeVisible();
  expect(screen.getByText('Восстановлено: 1 · Не удалось: 1 · Не подтверждено: 1')).toBeVisible();
  expect(screen.getByText('Восстановлено', { exact: true })).toBeVisible();
  expect(screen.getByText('Не удалось восстановить')).toBeVisible();
  expect(screen.getByText('Действие не завершилось: CompensationUnavailable')).toBeVisible();
  expect(screen.getByText('Внешний эффект действия может сохраниться.')).toBeVisible();
  expect(screen.getByText('Восстановление не подтверждено')).toBeVisible();
  expect(screen.getByText('В журнале нет записи компенсации для этого шага.')).toBeVisible();
  expect(screen.getByText('write-audit')).toBeVisible();
});

it('does not claim a rollback when the journal has no completed action yet', () => {
  renderSummary(compensationSummary([], 'running'), 'running');
  expect(
    screen.getByText('Журнал пока не содержит завершённых действий; компенсация ещё не записана.'),
  ).toBeVisible();
  expect(screen.queryByText('Восстановлено', { exact: true })).not.toBeInTheDocument();
});

it('does not claim a rollback when a terminal journal has no completed action', () => {
  renderSummary(compensationSummary([], 'canceled'), 'canceled');
  expect(
    screen.getByText('В журнале нет завершённых действий; восстановление не подтверждено.'),
  ).toBeVisible();
});

it('keeps a recorded undo failure next to the unknown effect of a failed action', () => {
  const summary = compensationSummary([failedCreate, failedUndoCreate], 'failed');

  expect(summary.entries).toEqual([
    {
      nodeId: 'create-user',
      name: 'create-user',
      outcome: 'unconfirmed',
      reason: 'execution-failed',
      detail: null,
    },
    {
      nodeId: 'create-user',
      name: 'create-user',
      outcome: 'failed',
      reason: 'compensation-failed',
      detail: 'Действие не завершилось: CompensationUnavailable',
    },
  ]);
  expect(summary).toMatchObject({ restored: 0, failed: 1, unconfirmed: 1 });
});

it('shows the saved undo result separately from an unknown failed effect', () => {
  const summary = compensationSummary([failedCreate, restoredUndoCreate], 'failed');
  expect(summary.entries).toEqual([
    {
      nodeId: 'create-user',
      name: 'create-user',
      outcome: 'unconfirmed',
      reason: 'execution-failed',
      detail: null,
    },
    {
      nodeId: 'create-user',
      name: 'create-user',
      outcome: 'restored',
      reason: null,
      detail: null,
    },
  ]);
  expect(summary).toMatchObject({ restored: 1, failed: 0, unconfirmed: 1 });
});

it('renders both records of one node without hiding the recorded failure', () => {
  renderSummary(compensationSummary([failedCreate, failedUndoCreate], 'failed'), 'failed');

  expect(screen.getByText('Восстановлено: 0 · Не удалось: 1 · Не подтверждено: 1')).toBeVisible();
  expect(screen.getByText('Не удалось восстановить')).toBeVisible();
  expect(screen.getByText('Действие не завершилось: CompensationUnavailable')).toBeVisible();
  expect(screen.getByText('Восстановление не подтверждено')).toBeVisible();
  expect(screen.getAllByText('create-user')).toHaveLength(2);
});

it('treats a terminal execution without a delivered close as an unproven effect', () => {
  expect(compensationSummary([unfinishedReplication], 'canceled').entries).toEqual([
    {
      nodeId: 'wait-replication',
      name: 'wait-replication',
      outcome: 'unconfirmed',
      reason: 'execution-unfinished',
      detail: null,
    },
  ]);
  expect(compensationSummary([unfinishedReplication], 'running').entries).toEqual([]);
});

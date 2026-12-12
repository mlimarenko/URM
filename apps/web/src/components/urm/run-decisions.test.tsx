import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import { api, ApiError, type RunDecision, type RunDecisionAction } from '@/api';
import { renderWithProviders } from '@/test/render';
import { RunDecisions } from './run-decisions';

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).createApiMock(importOriginal, {
    getRunDecisions: vi.fn(),
    submitRunDecision: vi.fn(),
  }),
);

const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

const wait: RunDecision = {
  wait_id: 'wait-d1',
  run_id: 'run-1',
  node_id: 'approve-node',
  occurrence: 1,
  kind: 'approval',
  status: 'waiting',
  revision: 3,
  action: null,
  opened_at: '2026-10-11T00:00:00Z',
  deadline_at: '2026-10-18T00:00:00Z',
  allowed_actions: ['approve', 'reject'],
};

function decided(action: RunDecisionAction, revision = 4): RunDecision {
  return { ...wait, status: 'decided', revision, action };
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'en');
  vi.mocked(api.getRunDecisions).mockResolvedValue({ items: [wait] });
});

it.each([
  ['approve', 'Approve', 'approval'] as const,
  ['reject', 'Reject', 'approval'] as const,
  ['resume', 'Resume', 'pause'] as const,
  ['skip', 'Skip step', 'pause'] as const,
])(
  'renders the server-permitted %s action for a %s wait and posts it once',
  async (action, label, kind) => {
    vi.mocked(api.getRunDecisions).mockResolvedValue({
      items: [{ ...wait, kind, allowed_actions: [action] }],
    });
    vi.mocked(api.submitRunDecision).mockResolvedValue(decided(action));
    renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

    expect(await screen.findByRole('heading', { name: 'Pending decisions' })).toBeVisible();
    expect(screen.getByText('approve-node')).toBeVisible();
    expect(screen.getByText(/Opened .* · due /)).toBeVisible();
    expect(screen.getAllByRole('button')).toHaveLength(1);
    await userEvent.click(screen.getByRole('button', { name: label }));

    expect(await screen.findByText('Decision recorded')).toBeVisible();
    expect(screen.getByText('Recorded action: ' + label, { exact: false })).toBeVisible();
    expect(screen.queryByRole('button', { name: label })).not.toBeInTheDocument();
    const call = vi.mocked(api.submitRunDecision).mock.calls[0];
    expect(call?.[0]).toBe('run-1');
    expect(call?.[1]).toBe('wait-d1');
    expect(call?.[2].action).toBe(action);
    expect(call?.[2].expected_revision).toBe(3);
    expect(call?.[2].decision_id).toMatch(uuid);
  },
);

it('keeps a wait with no server-permitted action visible and read-only', async () => {
  vi.mocked(api.getRunDecisions).mockResolvedValue({
    items: [{ ...wait, allowed_actions: [] }],
  });
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  expect(
    await screen.findByText('The server allows no action for you on this wait; it stays open.'),
  ).toBeVisible();
  expect(screen.getByText('approve-node')).toBeVisible();
  expect(screen.queryByRole('button')).not.toBeInTheDocument();
  expect(api.submitRunDecision).not.toHaveBeenCalled();
});

it('ignores an action the client cannot submit instead of inventing a permission', async () => {
  vi.mocked(api.getRunDecisions).mockResolvedValue({
    items: [{ ...wait, allowed_actions: ['delegate'] }],
  });
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  expect(
    await screen.findByText('The server allows no action for you on this wait; it stays open.'),
  ).toBeVisible();
  expect(screen.queryByRole('button')).not.toBeInTheDocument();
});

it('does not offer actions without runs.decide', async () => {
  renderWithProviders(<RunDecisions runId="run-1" canDecide={false} active />, {
    withSession: false,
  });
  expect(await screen.findByText('You lack the permission to decide run waits.')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument();
  expect(api.submitRunDecision).not.toHaveBeenCalled();
});

it('keeps the wait visible but not actionable once the run stops accepting decisions', async () => {
  renderWithProviders(<RunDecisions runId="run-1" canDecide active={false} />, {
    withSession: false,
  });
  expect(
    await screen.findByText(
      'The run finished, is being canceled, or its data was deleted: decisions are closed.',
    ),
  ).toBeVisible();
  expect(screen.getByText('approve-node')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument();
  expect(api.submitRunDecision).not.toHaveBeenCalled();
});

it('repeats an unconfirmed attempt with the same decision_id and revision', async () => {
  vi.mocked(api.submitRunDecision)
    .mockRejectedValueOnce(new ApiError(503, 'lost response'))
    .mockResolvedValueOnce(decided('approve'));
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
  expect(
    await screen.findByText(
      'Could not confirm the decision. Repeat the same action: the request is idempotent.',
    ),
  ).toBeVisible();
  expect(screen.queryByText('Decision recorded')).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole('button', { name: 'Approve' }));
  expect(await screen.findByText('Decision recorded')).toBeVisible();
  const calls = vi.mocked(api.submitRunDecision).mock.calls;
  expect(calls).toHaveLength(2);
  expect(calls[1]).toEqual(calls[0]);
});

it('shows the current wait after a conflict instead of a success', async () => {
  vi.mocked(api.getRunDecisions)
    .mockResolvedValueOnce({ items: [wait] })
    .mockResolvedValue({ items: [decided('approve', 5)] });
  vi.mocked(api.submitRunDecision).mockRejectedValue(new ApiError(409, 'stale revision'));
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
  expect(
    await screen.findByText(
      'The wait state changed. The current state is shown; the decision is not confirmed.',
    ),
  ).toBeVisible();
  expect(await screen.findByText('Decision recorded')).toBeVisible();
  expect(api.getRunDecisions).toHaveBeenCalledTimes(2);
});

it.each([
  [401, 'Session expired. Sign in again.'],
  [403, 'The server refused the decision: you are not assigned to this wait.'],
  [404, 'The wait was not found or the run data was deleted. Reload the page.'],
  [410, 'The wait was not found or the run data was deleted. Reload the page.'],
] as const)('keeps an HTTP %s refusal inline without a success state', async (status, message) => {
  vi.mocked(api.submitRunDecision).mockRejectedValue(new ApiError(status, 'private backend text'));
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(message);
  expect(screen.queryByText('private backend text')).not.toBeInTheDocument();
  expect(screen.queryByText('Decision recorded')).not.toBeInTheDocument();
});

it('disables every action while one decision is in flight', async () => {
  const settle: { current: ((value: RunDecision) => void) | null } = { current: null };
  vi.mocked(api.submitRunDecision).mockImplementation(
    () =>
      new Promise<RunDecision>((resolve) => {
        settle.current = resolve;
      }),
  );
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
  expect(screen.getByRole('button', { name: 'Sending…' })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Reject' })).toBeDisabled();
  await userEvent.click(screen.getByRole('button', { name: 'Reject' }));
  expect(api.submitRunDecision).toHaveBeenCalledTimes(1);
  settle.current?.(decided('approve'));
  expect(await screen.findByText('Decision recorded')).toBeVisible();
});

it('reports a transport failure as unconfirmed and keeps the action available', async () => {
  vi.mocked(api.submitRunDecision).mockRejectedValue(new Error('Failed to fetch'));
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(
    'Could not confirm the decision. Repeat the same action: the request is idempotent.',
  );
  expect(screen.queryByText('Decision recorded')).not.toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Approve' })).toBeEnabled();
});

it('loads a decision already recorded on another client as read-only', async () => {
  vi.mocked(api.getRunDecisions).mockResolvedValue({ items: [decided('approve')] });
  renderWithProviders(<RunDecisions runId="run-1" canDecide active />, { withSession: false });

  expect(await screen.findByText('Decision recorded')).toBeVisible();
  expect(screen.getByText('Recorded action: Approve', { exact: false })).toBeVisible();
  expect(screen.queryByRole('button')).not.toBeInTheDocument();
});

it('queries its own run only and shows nothing when no wait is open', async () => {
  vi.mocked(api.getRunDecisions).mockResolvedValue({ items: [] });
  renderWithProviders(<RunDecisions runId="run-2" canDecide active />, { withSession: false });
  await waitFor(() => {
    expect(api.getRunDecisions).toHaveBeenCalledExactlyOnceWith('run-2');
  });
  expect(screen.queryByRole('heading', { name: 'Pending decisions' })).not.toBeInTheDocument();
});

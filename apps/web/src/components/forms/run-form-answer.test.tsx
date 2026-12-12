import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { api, ApiError, type RunFormWait } from '@/api';
import { renderWithProviders } from '@/test/render';
import { RunFormAnswer } from './run-form-answer';

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).createApiMock(importOriginal, {
    getRunFormWait: vi.fn(),
    submitRunForm: vi.fn(),
  }),
);
const wait: RunFormWait = {
  wait_id: 'wait-a',
  run_id: 'run-1',
  step_id: 'step-a',
  node_id: 'ask-a',
  attempt: 1,
  status: 'waiting',
  revision: 1,
  delivery_revision: 0,
  submission_id: null,
  opened_at: '2026-10-11T00:00:00Z',
  deadline_at: null,
  values: null,
  outcome: null,
  temporal_workflow_id: 'workflow-1',
  temporal_run_id: 'temporal-1',
  schema: {
    type: 'object',
    additionalProperties: false,
    required: ['credential'],
    properties: {
      count: { type: 'integer', title: 'Count', default: 7 },
      enabled: { type: 'boolean', title: 'Enabled', default: false },
      credential: { type: 'string', title: 'Credential', writeOnly: true },
    },
  },
};
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'en');
  vi.mocked(api.getRunFormWait).mockResolvedValue(wait);
});
afterEach(() => vi.unstubAllGlobals());

it('uses only the pinned nonsecret proposal and links fixed rejection reasons to fields', async () => {
  vi.mocked(api.getRunFormWait).mockResolvedValue({
    ...wait,
    initial_values: { count: 0, enabled: true, credential: 'must-not-prefill' },
    diagnostics: [
      { field: 'count', reason_code: 'occupied' },
      { field: 'credential', reason_code: 'occupied' },
      { field: 'count', reason_code: 'private-provider-message' },
    ],
  });
  renderWithProviders(<RunFormAnswer runId="run-1" waitId="wait-a" name="Confirm" active />, {
    withSession: false,
  });
  const count = await screen.findByLabelText('Count', { exact: false });
  expect(count).toHaveValue(0);
  expect(count).toHaveAttribute('aria-invalid', 'true');
  expect(count).toHaveAccessibleDescription(/Count: This value is occupied\. Choose another\./);
  expect(screen.getByLabelText('Credential', { exact: false })).toHaveValue('');
  expect(screen.queryByText('private-provider-message')).not.toBeInTheDocument();
});

it('keeps one submission identity and pinned revision for unchanged retry, clears secret controls on acceptance', async () => {
  vi.stubGlobal('crypto', {
    getRandomValues: globalThis.crypto.getRandomValues.bind(globalThis.crypto),
  });
  vi.mocked(api.submitRunForm)
    .mockRejectedValueOnce(new ApiError(503, 'raw backend failure'))
    .mockResolvedValueOnce({ ...wait, status: 'submitted', revision: 2, values: { count: 7 } });
  renderWithProviders(<RunFormAnswer runId="run-1" waitId="wait-a" name="First" active />, {
    withSession: false,
  });
  const secret = await screen.findByLabelText('Credential', { exact: false });
  expect(secret).toHaveAttribute('type', 'password');
  await userEvent.type(secret, 'synthetic-answer');
  await userEvent.click(screen.getByRole('button', { name: 'Submit answer' }));
  await screen.findByRole('alert');
  expect(screen.queryByText('raw backend failure')).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Submit answer' }));
  await screen.findByText('Answer accepted. This form cannot be answered again.');
  const first = vi.mocked(api.submitRunForm).mock.calls[0];
  expect(first).toEqual([
    'run-1',
    'wait-a',
    {
      revision: 1,
      submission_id: first?.[2].submission_id,
      values: {
        count: 7,
        enabled: false,
        credential: 'synthetic-answer',
      },
    },
  ]);
  expect(first?.[2].submission_id).toMatch(
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
  );
  expect(vi.mocked(api.submitRunForm).mock.calls[1]).toEqual(first);
  expect(screen.queryByLabelText('Credential', { exact: false })).not.toBeInTheDocument();
  expect(Object.values(localStorage)).not.toContain('synthetic-answer');
});

it('does not claim a changed payload replaced an ambiguously accepted answer', async () => {
  vi.mocked(api.submitRunForm)
    .mockRejectedValueOnce(new ApiError(503, 'lost response'))
    .mockRejectedValueOnce(new ApiError(409, 'conflict'));
  renderWithProviders(<RunFormAnswer runId="run-1" waitId="wait-a" name="First" active />, {
    withSession: false,
  });
  await userEvent.type(await screen.findByLabelText('Credential', { exact: false }), 'first');
  await userEvent.click(screen.getByRole('button', { name: 'Submit answer' }));
  await screen.findByRole('alert');
  await userEvent.type(screen.getByLabelText('Credential', { exact: false }), '-changed');
  await userEvent.click(screen.getByRole('button', { name: 'Submit answer' }));
  await screen.findByText(/an edited answer will not replace/);
  expect(vi.mocked(api.submitRunForm).mock.calls[0]?.[2].submission_id).not.toEqual(
    vi.mocked(api.submitRunForm).mock.calls[1]?.[2].submission_id,
  );
  expect(screen.queryByText(/Answer accepted/)).not.toBeInTheDocument();
});

it.each([403, 409, 410])(
  'shows a distinct protected-boundary state for HTTP %s without schema',
  async (status) => {
    vi.mocked(api.getRunFormWait).mockRejectedValue(new ApiError(status, 'private backend text'));
    renderWithProviders(<RunFormAnswer runId="run-1" waitId="wait-a" name="First" active />, {
      withSession: false,
    });
    const messages = {
      403: /Only the initiator/,
      409: /The form changed/,
      410: /Run data was deleted/,
    };
    await screen.findByText(messages[status as 403 | 409 | 410]);
    expect(screen.queryByText('private backend text')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Submit answer' })).not.toBeInTheDocument();
  },
);

it('separates sequential wait drafts and never submits on a terminal run', async () => {
  function Harness() {
    const [second, setSecond] = useState(false);
    return (
      <>
        <button
          onClick={() => {
            setSecond(true);
          }}
        >
          Open B
        </button>
        <RunFormAnswer
          key={second ? 'b' : 'a'}
          runId="run-1"
          waitId={second ? 'wait-b' : 'wait-a'}
          name={second ? 'B' : 'A'}
          active={!second}
        />
      </>
    );
  }
  renderWithProviders(<Harness />, { withSession: false });
  await userEvent.type(await screen.findByLabelText('Credential', { exact: false }), 'draft-a');
  vi.mocked(api.getRunFormWait).mockResolvedValue({
    ...wait,
    wait_id: 'wait-b',
    step_id: 'step-b',
  });
  await userEvent.click(screen.getByRole('button', { name: 'Open B' }));
  await screen.findByText('The wait has ended. Answers are no longer accepted.');
  expect(api.getRunFormWait).not.toHaveBeenCalledWith('run-1', 'wait-b');
  expect(screen.queryByLabelText('Credential', { exact: false })).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Submit answer' })).not.toBeInTheDocument();
  expect(api.submitRunForm).not.toHaveBeenCalled();
});

it.each([false, true])(
  'renders inactive accepted=%s from metadata without a protected fetch or retry',
  async (accepted) => {
    vi.mocked(api.getRunFormWait).mockRejectedValue(new ApiError(409, 'terminal fence'));
    renderWithProviders(
      <RunFormAnswer runId="run-1" waitId="wait-a" name="A" active={false} accepted={accepted} />,
      { withSession: false },
    );
    expect(await screen.findByRole('status')).toHaveTextContent(
      accepted
        ? 'Answer accepted. This form cannot be answered again.'
        : 'The wait has ended. Answers are no longer accepted.',
    );
    expect(api.getRunFormWait).not.toHaveBeenCalled();
    expect(screen.queryByRole('button', { name: 'Retry' })).not.toBeInTheDocument();
  },
);

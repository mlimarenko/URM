import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { api, ApiError } from '@/api';
import { RetentionSettings } from './retention-settings';

vi.mock('@/api', async (original) =>
  (await import('@/test/mocks')).createApiMock(original, {
    getRetention: vi.fn(),
    getRetentionHistory: vi.fn(),
    previewRetention: vi.fn(),
    putRetention: vi.fn(),
  }),
);
const policy = {
  revision: 1,
  enabled: false,
  payload_days: null,
  log_days: null,
  output_days: null,
  updated_at: '2026-01-01T00:00:00Z',
  batch_limit: 100,
  interval_seconds: 60,
};
const impact = {
  policy_revision: 1,
  as_of: '2026-01-01T00:00:00Z',
  candidate_runs: 3,
  payload_runs: 3,
  log_runs: 0,
  output_runs: 0,
  batch_limit: 100,
  has_more: true,
};
beforeEach(() => {
  vi.resetAllMocks();
  localStorage.setItem('urm.language', 'en');
  vi.mocked(api.getRetention).mockResolvedValue(policy);
  vi.mocked(api.getRetentionHistory).mockResolvedValue({ items: [], has_more: false });
  vi.mocked(api.previewRetention).mockResolvedValue(impact);
});
function setup() {
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <I18nProvider>
        <RetentionSettings />
      </I18nProvider>
    </QueryClientProvider>,
  );
}

it('keeps the completion time separate from the cleanup result and its counts', async () => {
  vi.mocked(api.getRetentionHistory).mockResolvedValue({
    items: [
      {
        id: '855ebf6e-1974-45ee-a77f-0e357373a60c',
        policy_revision: 1,
        started_at: '2026-01-01T00:00:00Z',
        finished_at: '2026-01-01T00:00:05Z',
        status: 'partial',
        selected_runs: 7,
        cleaned_runs: 5,
        failed_runs: 2,
      },
    ],
    has_more: false,
  });
  setup();

  const row = await screen.findByRole('row', { name: /partial/i });
  const [time, result] = within(row).getAllByRole('cell');
  expect(result).toHaveTextContent(/partial\s*Selected\s*7\s*Cleaned\s*5\s*Failed\s*2/i);
  expect(result).not.toHaveTextContent(time?.textContent ?? '');
});

it('steps through the allowed day counts and previews the changed value', async () => {
  setup();
  const user = userEvent.setup();
  const field = await screen.findByRole('spinbutton', { name: 'Payload, days' });
  const decrease = screen.getByRole('button', { name: 'Decrease Payload, days' });
  const increase = screen.getByRole('button', { name: 'Increase Payload, days' });

  expect(decrease).toBeDisabled();
  await user.click(increase);
  expect(field).toHaveValue(1);
  expect(decrease).toBeDisabled();
  await user.click(increase);
  expect(field).toHaveValue(2);
  await user.click(decrease);
  expect(field).toHaveValue(1);
  await user.clear(field);
  await user.type(field, '36500');
  expect(increase).toBeDisabled();

  await user.click(screen.getByRole('button', { name: 'Preview impact' }));
  expect(await screen.findByText(/Next batch/)).toBeVisible();
  expect(api.previewRetention).toHaveBeenCalledWith(
    {
      expected_revision: 1,
      enabled: false,
      payload_days: 36500,
      log_days: null,
      output_days: null,
    },
    expect.anything(),
  );
  expect(api.putRetention).not.toHaveBeenCalled();
});

it('loads disabled forever defaults and previews without saving; activation needs confirmation', async () => {
  setup();
  const user = userEvent.setup();
  const enabled = await screen.findByRole('checkbox', { name: 'Enable automatic cleanup' });
  expect(enabled).not.toBeChecked();
  expect(screen.getByLabelText('Payload, days')).toHaveValue(null);
  const previewButton = screen.getByRole('button', { name: 'Preview impact' });
  expect(previewButton).not.toHaveAccessibleDescription(/Run a preview/);
  await user.type(screen.getByLabelText('Payload, days'), '30');
  await user.click(enabled);
  expect(screen.getByRole('button', { name: 'Save policy' })).toBeDisabled();
  expect(previewButton).toHaveAccessibleDescription(/Run a preview with the current values/);
  await user.click(previewButton);
  expect(await screen.findByText(/Next batch/)).toBeVisible();
  expect(previewButton).not.toHaveAccessibleDescription(/Run a preview/);
  expect(api.putRetention).not.toHaveBeenCalled();
  await user.click(screen.getByRole('button', { name: 'Save policy' }));
  expect(api.putRetention).not.toHaveBeenCalled();
  vi.mocked(api.putRetention).mockResolvedValue({
    ...policy,
    revision: 2,
    enabled: true,
    payload_days: 30,
  });
  await user.click(screen.getByRole('button', { name: 'Confirm and save' }));
  await waitFor(() => {
    expect(api.putRetention).toHaveBeenCalledWith(
      {
        expected_revision: 1,
        enabled: true,
        payload_days: 30,
        log_days: null,
        output_days: null,
      },
      expect.anything(),
    );
  });
});
it('preserves draft on conflict and reports partial and failed history', async () => {
  vi.mocked(api.getRetentionHistory).mockResolvedValue({
    has_more: true,
    items: ['partial', 'failed'].map((status, index) => ({
      id: `00000000-0000-4000-8000-00000000000${String(index)}`,
      policy_revision: 1,
      started_at: policy.updated_at,
      finished_at: policy.updated_at,
      status: status as 'partial' | 'failed',
      selected_runs: 3,
      cleaned_runs: 1,
      failed_runs: 2,
    })),
  });
  vi.mocked(api.putRetention).mockRejectedValue(new ApiError(409, 'raw'));
  setup();
  const user = userEvent.setup();
  await screen.findByRole('checkbox', { name: 'Enable automatic cleanup' });
  await user.type(screen.getByLabelText('Payload, days'), '30');
  await user.click(screen.getByRole('button', { name: 'Save policy' }));
  expect(await screen.findByText(/policy changed on the server/)).toBeVisible();
  expect(screen.getByLabelText('Payload, days')).toHaveValue(30);
  expect(screen.getByText(/partially|partial/)).toBeVisible();
  expect(screen.getByRole('row', { name: /failed.*selected/i })).toBeVisible();
  expect(screen.getByText(/Only part of the history/)).toBeVisible();
});

it('invalidates preview on edits and shows a localized rejection without losing the draft', async () => {
  vi.mocked(api.putRetention).mockRejectedValue(new ApiError(400, 'private server detail'));
  setup();
  const user = userEvent.setup();
  await screen.findByRole('checkbox', { name: 'Enable automatic cleanup' });
  const field = screen.getByLabelText('Payload, days');
  await user.type(field, '30');
  await user.click(screen.getByRole('button', { name: 'Preview impact' }));
  await screen.findByText(/Next batch/);
  await user.type(field, '0');
  expect(screen.queryByText(/Next batch/)).not.toBeInTheDocument();
  await user.click(screen.getByRole('button', { name: 'Save policy' }));
  expect(await screen.findByText(/Request failed/)).toBeVisible();
  expect(screen.queryByText('private server detail')).not.toBeInTheDocument();
  expect(field).toHaveValue(300);
});

it('does not treat a load error as a safe policy', async () => {
  vi.mocked(api.getRetention).mockRejectedValue(new Error('unavailable'));
  setup();
  expect(await screen.findByText(/Request failed/)).toBeVisible();
  expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
});

it('discards a successful impact when a repeated preview fails', async () => {
  setup();
  const user = userEvent.setup();
  await screen.findByRole('checkbox', { name: 'Enable automatic cleanup' });
  expect(screen.getByText('No cleanup history yet.')).toBeVisible();
  await user.type(screen.getByLabelText('Payload, days'), '30');
  await user.click(screen.getByRole('checkbox', { name: 'Enable automatic cleanup' }));
  await user.click(screen.getByRole('button', { name: 'Preview impact' }));
  expect(await screen.findByText(/Next batch/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Save policy' })).toBeEnabled();
  let rejectPreview: (error: Error) => void = () => {
    throw new Error('preview not started');
  };
  vi.mocked(api.previewRetention).mockImplementationOnce(
    () =>
      new Promise((_resolve, reject) => {
        rejectPreview = reject;
      }),
  );
  await user.click(screen.getByRole('button', { name: 'Preview impact' }));
  expect(await screen.findByText('Calculating impact…')).toBeVisible();
  expect(screen.queryByText(/Next batch/)).not.toBeInTheDocument();
  rejectPreview(new Error('network failure'));
  expect(await screen.findByText(/Request failed/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Save policy' })).toBeDisabled();
  expect(api.putRetention).not.toHaveBeenCalled();
});

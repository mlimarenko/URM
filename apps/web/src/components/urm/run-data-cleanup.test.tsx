import '@/test/run-tool-mocks';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError, type RunSummary } from '@/api';
import { renderWithProviders } from '@/test/render';
import { runToolApiMocks } from '@/test/test-doubles';
import { RunDataCleanup } from './run-data-cleanup';

const RUN = 'ed8bfc6b-67f4-4ff3-b145-93ba59cc9a61';
const run: RunSummary = {
  id: RUN,
  workflow_type: 'urm.run-template',
  template_name: 'fixture-process',
  template_revision: 1,
  template_run_request_id: 'fixture-request',
  schedule_id: null,
  is_dry_run: false,
  source_id: null,
  source_name: null,
  status: 'succeeded',
  started_at: '2026-10-07T10:00:00Z',
  finished_at: '2026-10-07T10:01:00Z',
  error: null,
  cancel_requested_at: null,
  cancel_requested_by: null,
  temporal_workflow_id: 'fixture-workflow',
  temporal_run_id: 'fixture-run',
  payload_cleaned_at: null,
  payload_cleanup_available: true,
  payload_cleanup_unavailable_reason: null,
};

const onCleaned = vi.fn();

function CachedDetailFixture() {
  const detail = useQuery<string>({
    queryKey: ['runs', RUN],
    queryFn: () => Promise.reject(new ApiError(503, 'refresh unavailable')),
    staleTime: Infinity,
    retry: false,
  });
  return <output>{detail.isError ? 'fixture-refresh-failed' : (detail.data ?? '')}</output>;
}

function Fixture({ initial = run }: Readonly<{ initial?: RunSummary }>) {
  const [current, setCurrent] = useState(initial);
  const [cleaned, setCleaned] = useState(!!initial.payload_cleaned_at);
  return (
    <>
      <button
        onClick={() => {
          runToolApiMocks.permissions = ['runs.read'];
          setCurrent({ ...current });
        }}
      >
        fixture-revoke
      </button>
      <button
        onClick={() => {
          runToolApiMocks.permissions = ['runs.read', 'runs.data.cleanup'];
          setCurrent({ ...current });
        }}
      >
        fixture-restore
      </button>
      <RunDataCleanup
        run={current}
        cleaned={cleaned}
        onCleaned={() => {
          onCleaned();
          setCleaned(true);
        }}
      />
    </>
  );
}

async function confirmFullCleanup() {
  await userEvent.click(screen.getByRole('button', { name: 'Удалить данные выполнения' }));
  await userEvent.type(screen.getByRole('textbox'), RUN);
  await userEvent.click(
    within(screen.getByRole('dialog')).getByRole('button', { name: 'Удалить данные выполнения' }),
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  runToolApiMocks.permissions = ['runs.read', 'runs.data.cleanup'];
  runToolApiMocks.cleanupRunData.mockResolvedValue(undefined);
});

describe('run data cleanup', () => {
  it('clears cached payloads even if refresh fails and ignores an older in-flight response', async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client.setQueryData(['runs', RUN], 'fixture-retained-detail');
    client.setQueryData(['run-step-logs', RUN, 'step', 1], 'fixture-retained-log');
    client.setQueryData(['run-graph', RUN], 'fixture-retained-graph');
    const toolsKey = ['run-step-tools', RUN, 'step', 1];
    client.setQueryData(toolsKey, 'fixture-retained-tools');
    let complete: (value: string) => void = () => {
      throw new Error('query did not start');
    };
    const older = client
      .query({
        queryKey: toolsKey,
        queryFn: () =>
          new Promise<string>((resolve) => {
            complete = resolve;
          }),
      })
      .catch(() => undefined);
    renderWithProviders(
      <QueryClientProvider client={client}>
        <CachedDetailFixture />
        <Fixture />
      </QueryClientProvider>,
      { withSession: false },
    );
    expect(screen.getByText('fixture-retained-detail')).toBeInTheDocument();
    await confirmFullCleanup();
    expect(await screen.findByText('fixture-refresh-failed')).toBeInTheDocument();
    await act(async () => {
      complete('fixture-stale-tools-response');
      await older;
    });
    expect(client.getQueryData(['runs', RUN])).toBeUndefined();
    expect(client.getQueryData(['run-step-logs', RUN, 'step', 1])).toBeUndefined();
    expect(client.getQueryData(['run-graph', RUN])).toBeUndefined();
    expect(client.getQueryData(toolsKey)).toBeUndefined();
    expect(screen.queryByText('fixture-retained-detail')).not.toBeInTheDocument();
  });

  it('requires the whole UUID and erases an eligible empty run only after confirmation', async () => {
    renderWithProviders(<Fixture />, { withSession: false });
    await userEvent.click(screen.getByRole('button', { name: 'Удалить данные выполнения' }));
    const confirm = within(screen.getByRole('dialog')).getByRole('button', {
      name: 'Удалить данные выполнения',
    });
    expect(confirm).toBeDisabled();
    const input = screen.getByRole('textbox');
    await userEvent.type(input, RUN.slice(0, 8));
    expect(confirm).toBeDisabled();
    await userEvent.clear(input);
    await userEvent.type(input, RUN);
    await userEvent.click(confirm);
    await waitFor(() => {
      expect(onCleaned).toHaveBeenCalledOnce();
    });
    expect(runToolApiMocks.cleanupRunData).toHaveBeenCalledExactlyOnceWith(RUN);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(
      screen.queryByRole('button', { name: 'Удалить данные выполнения' }),
    ).not.toBeInTheDocument();
  });

  it.each([
    { permissions: ['runs.read'] },
    { permissions: ['runs.read', 'runs.tools.cleanup'] },
    { permissions: ['runs.data.cleanup'] },
  ])('does not broaden %j permissions', ({ permissions }) => {
    runToolApiMocks.permissions = permissions;
    renderWithProviders(<Fixture />, { withSession: false });
    expect(
      screen.queryByRole('button', { name: 'Удалить данные выполнения' }),
    ).not.toBeInTheDocument();
  });

  it('closes on permission revocation and does not reopen when permission returns', async () => {
    renderWithProviders(<Fixture />, { withSession: false });
    await userEvent.click(screen.getByRole('button', { name: 'Удалить данные выполнения' }));
    await userEvent.type(screen.getByRole('textbox'), RUN);
    fireEvent.click(screen.getByRole('button', { name: 'fixture-revoke', hidden: true }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'fixture-restore' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(runToolApiMocks.cleanupRunData).not.toHaveBeenCalled();
  });

  it.each([
    ['running', 'Удаление доступно только после завершения запуска.'],
    [
      'identity_unavailable',
      'Связь с заявкой запуска не подтверждена. Полное удаление недоступно.',
    ],
    [
      'lifecycle_pending',
      'Завершение заявки или формы ещё не подтверждено. Обновите страницу позже.',
    ],
    [
      'resource_operation_retained',
      'Запуск связан с ресурсной операцией. Ее данные и данные связанных запусков сохраняются.',
    ],
  ] as const)('explains server refusal %s rather than guessing eligibility', (reason, hint) => {
    renderWithProviders(
      <Fixture
        initial={{
          ...run,
          payload_cleanup_available: false,
          payload_cleanup_unavailable_reason: reason,
        }}
      />,
      { withSession: false },
    );
    expect(screen.getByRole('button', { name: 'Удалить данные выполнения' })).toBeDisabled();
    expect(screen.getByText(hint)).toBeInTheDocument();
    expect(runToolApiMocks.cleanupRunData).not.toHaveBeenCalled();
  });

  it('does not expose raw server errors or claim success after a conflict', async () => {
    runToolApiMocks.cleanupRunData.mockRejectedValue(
      new ApiError(409, 'private server diagnostic'),
    );
    renderWithProviders(<Fixture />, { withSession: false });
    await confirmFullCleanup();
    expect(await screen.findByRole('alert')).toHaveTextContent('Удаление не выполнено');
    expect(screen.queryByText('private server diagnostic')).not.toBeInTheDocument();
    expect(onCleaned).not.toHaveBeenCalled();
  });

  it.each([
    [new ApiError(401, 'private diagnostic'), 'Недостаточно прав для этого действия.'],
    [new ApiError(403, 'private diagnostic'), 'Недостаточно прав для этого действия.'],
    [new ApiError(503, 'private diagnostic'), 'Удалить данные не удалось.'],
    [new Error('private diagnostic'), 'Удалить данные не удалось.'],
  ])('classifies cleanup failure %s without exposing its diagnostic', async (error, message) => {
    runToolApiMocks.cleanupRunData.mockRejectedValue(error);
    renderWithProviders(<Fixture />, { withSession: false });
    await confirmFullCleanup();
    expect(await screen.findByRole('alert')).toHaveTextContent(message);
    expect(screen.queryByText('private diagnostic')).not.toBeInTheDocument();
    expect(onCleaned).not.toHaveBeenCalled();
  });
});

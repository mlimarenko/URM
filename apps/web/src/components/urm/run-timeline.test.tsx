import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { RunStep, RunStepLogPage, RunToolResultPage } from '@/api';
import { renderWithProviders } from '@/test/render';
import { runToolApiMocks } from '@/test/test-doubles';
import { RunTimeline } from './run-timeline';

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/test-doubles')).runStepApiMock(importOriginal),
);
vi.mock('@/hooks/use-session', () => import('@/test/test-doubles').then((m) => m.runToolSession));

const RUN = 'ed8bfc6b-67f4-4ff3-b145-93ba59cc9a61';
const EXEC_ID = 'be3832ce-040b-41eb-8b42-767b24c0d4b6';
const COMP_ID = 'f9cad202-51e3-44d6-bf3d-3d19c18b0c83';

const step = (value: RunStep) => value;

function logPage(attempt: number): RunStepLogPage {
  return {
    items: [],
    has_more: false,
    next_after: null,
    attempt,
    log_cleaned_at: null,
    output_cleaned_at: null,
  };
}

function toolPage(attempt: number): RunToolResultPage {
  return { run_id: RUN, step_id: EXEC_ID, attempt, cleaned_at: null, items: [] };
}

function render(
  steps: RunStep[],
  runStatus: 'running' | 'succeeded' | 'failed' | 'canceled' = 'succeeded',
) {
  return renderWithProviders(<RunTimeline runId={RUN} runStatus={runStatus} steps={steps} />, {
    withSession: false,
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  runToolApiMocks.permissions = ['runs.read', 'runs.tools.cleanup'];
  runToolApiMocks.getRunStepLogs.mockImplementation((_runId, _stepId, query: { attempt: number }) =>
    Promise.resolve(logPage(query.attempt)),
  );
  runToolApiMocks.getRunToolResults.mockImplementation(
    (_runId, _stepId, query: { attempt: number }) => Promise.resolve(toolPage(query.attempt)),
  );
  localStorage.setItem('urm.language', 'ru');
});

const twoAttempts = step({
  id: EXEC_ID,
  name: 'create-user',
  node_id: 'create-user',
  phase: 'execution',
  form_wait_id: null,
  status: 'succeeded',
  attempt: 2,
  max_attempts: 5,
  started_at: '2026-10-01T09:05:00Z',
  finished_at: '2026-10-01T09:05:02Z',
  detail: 'latest',
  inputs: { attempt: 'latest-input' },
  outputs: { attempt: 'latest-output' },
  attempts: [
    {
      id: 'a1',
      attempt: 1,
      max_attempts: 5,
      status: 'failed',
      started_at: '2026-10-01T09:00:00Z',
      finished_at: '2026-10-01T09:00:01Z',
      detail: 'first failed',
      inputs: { attempt: 'first-input' },
      outputs: { attempt: 'first-output' },
    },
    {
      id: 'a2',
      attempt: 2,
      max_attempts: 5,
      status: 'succeeded',
      started_at: '2026-10-01T09:05:00Z',
      finished_at: '2026-10-01T09:05:02Z',
      detail: 'latest',
      inputs: { attempt: 'latest-input' },
      outputs: { attempt: 'latest-output' },
    },
  ],
});

function CleanupTimelineFixture() {
  const [cleaned, setCleaned] = useState(false);
  return (
    <>
      <button
        onClick={() => {
          setCleaned(true);
        }}
      >
        fixture-cleanup
      </button>
      <RunTimeline runId={RUN} runStatus="succeeded" steps={[twoAttempts]} cleaned={cleaned} />
    </>
  );
}

async function selectFirstAttempt() {
  const row = screen.getByRole('button', { name: /create-user/ });
  await userEvent.click(row);
  await userEvent.click(screen.getByRole('combobox', { name: 'Попытка шага' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Попытка 1' }));
  return row;
}

describe('run timeline attempt selection', () => {
  it('reveals raw attempt failure only in technical details', async () => {
    render([twoAttempts]);
    await selectFirstAttempt();
    expect(screen.getByText('first failed')).not.toBeVisible();
    await userEvent.click(screen.getByText('Технические сведения'));
    expect(screen.getByText('first failed')).toBeVisible();
  });

  it('preserves attempt, log search and payload disclosure across folding a step', async () => {
    render([twoAttempts]);
    const row = await selectFirstAttempt();
    const search = screen.getByRole('textbox', { name: 'Поиск по загруженному журналу' });
    await userEvent.type(search, 'retained search');
    await userEvent.click(screen.getByText('Технические сведения'));
    await userEvent.click(row);
    expect(search).not.toBeVisible();
    await userEvent.click(row);
    expect(screen.getByRole('combobox', { name: 'Попытка шага' })).toHaveTextContent('Попытка 1');
    expect(search).toHaveValue('retained search');
    expect(screen.getByText('first-input')).toBeVisible();
  });

  it('keeps a readable step failure visible without exposing the raw message or requesting logs', () => {
    render(
      [
        {
          ...twoAttempts,
          status: 'failed',
          detail: 'Membership change rejected',
          attempts: twoAttempts.attempts.map((item) =>
            item.attempt === 2
              ? { ...item, status: 'failed', detail: 'Membership change rejected' }
              : item,
          ),
        },
      ],
      'failed',
    );
    expect(
      screen.getByText('Шаг завершился ошибкой. Откройте его, чтобы проверить попытки и журнал.'),
    ).toBeVisible();
    expect(screen.queryByText('Membership change rejected')).not.toBeInTheDocument();
    expect(runToolApiMocks.getRunStepLogs).not.toHaveBeenCalled();
  });
  it('shows the recorded failure reason when opening its actual attempt', async () => {
    render([twoAttempts]);
    await selectFirstAttempt();
    await userEvent.click(screen.getByText('Технические сведения'));
    expect(screen.getByText('first failed')).toBeVisible();
    expect(screen.getByText('Попытка 1 · лимит 5')).toBeVisible();
    await waitFor(() => {
      expect(runToolApiMocks.getRunStepLogs).toHaveBeenLastCalledWith(
        RUN,
        EXEC_ID,
        expect.objectContaining({ attempt: 1 }),
        expect.anything(),
      );
    });
  });
  it('keeps attempt metadata but hides all cached payloads after full cleanup', async () => {
    renderWithProviders(<CleanupTimelineFixture />, { withSession: false });
    await userEvent.click(screen.getByRole('button', { name: /create-user/ }));
    expect(await screen.findByText('latest-input')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'fixture-cleanup' }));
    expect(screen.getByText('Попытка 2 · лимит 5')).toBeInTheDocument();
    expect(screen.getByText('Данные выполнения удалены.')).toBeInTheDocument();
    expect(screen.queryByText('latest-input')).not.toBeInTheDocument();
    expect(screen.queryByText('latest-output')).not.toBeInTheDocument();
    expect(screen.queryByTestId('step-log-panel')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Обновить результаты' })).not.toBeInTheDocument();
  });

  it('retains the selected attempt but never restores its payloads when reopening after cleanup', async () => {
    renderWithProviders(<CleanupTimelineFixture />, { withSession: false });
    const row = await selectFirstAttempt();
    await userEvent.click(screen.getByText('Технические сведения'));
    expect(screen.getByText('first-input')).toBeVisible();
    await userEvent.click(row);
    await userEvent.click(screen.getByRole('button', { name: 'fixture-cleanup' }));
    runToolApiMocks.getRunStepLogs.mockClear();
    runToolApiMocks.getRunToolResults.mockClear();
    await userEvent.click(row);
    expect(screen.getByRole('combobox', { name: 'Попытка шага' })).toHaveTextContent('Попытка 1');
    expect(screen.getByText('Попытка 1 · лимит 5')).toBeVisible();
    expect(screen.getByText('Данные выполнения удалены.')).toBeVisible();
    for (const payload of ['first-input', 'first-output', 'first failed', 'latest']) {
      expect(screen.queryByText(payload)).not.toBeInTheDocument();
    }
    expect(screen.queryByText('Технические сведения')).not.toBeInTheDocument();
    expect(screen.queryByTestId('step-log-panel')).not.toBeInTheDocument();
    expect(runToolApiMocks.getRunStepLogs).not.toHaveBeenCalled();
    expect(runToolApiMocks.getRunToolResults).not.toHaveBeenCalled();
  });

  it('defaults to the latest attempt and shows its inputs, outputs and status', async () => {
    render([twoAttempts]);
    await userEvent.click(screen.getByRole('button', { name: /create-user/ }));
    expect(await screen.findByText('Попытка 2 · лимит 5')).toBeInTheDocument();
    expect(screen.getByText('latest-input')).toBeInTheDocument();
    expect(screen.getByText('latest-output')).toBeInTheDocument();
  });

  it('shows an earlier attempt with its own inputs, outputs and status, and queries the step UUID', async () => {
    render([twoAttempts]);
    await userEvent.click(screen.getByRole('button', { name: /create-user/ }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Попытка шага' }));
    await userEvent.click(await screen.findByRole('option', { name: 'Попытка 1' }));

    expect(await screen.findByText('Попытка 1 · лимит 5')).toBeInTheDocument();
    expect(screen.getByText('first-input')).toBeInTheDocument();
    expect(screen.getByText('first-output')).toBeInTheDocument();
    expect(screen.queryByText('latest-input')).toBeNull();
    const detail = document.getElementById(`step-${EXEC_ID}`);
    if (detail === null) throw new Error('Expanded step is missing');
    expect(within(detail).getByText('ошибка')).toBeInTheDocument();

    await waitFor(() => {
      expect(runToolApiMocks.getRunStepLogs).toHaveBeenLastCalledWith(
        RUN,
        EXEC_ID,
        expect.objectContaining({ attempt: 1 }),
        expect.anything(),
      );
    });
    expect(runToolApiMocks.getRunToolResults).toHaveBeenLastCalledWith(
      RUN,
      EXEC_ID,
      { attempt: 1 },
      expect.anything(),
    );
  });

  it('offers only the recorded ordinals, never every value up to max_attempts', async () => {
    const sparse = step({
      ...twoAttempts,
      attempt: 1,
      max_attempts: 5,
      attempts: [
        {
          id: 'a1',
          attempt: 1,
          max_attempts: 5,
          status: 'failed',
          started_at: '2026-10-01T09:00:00Z',
          finished_at: '2026-10-01T09:00:01Z',
          detail: null,
          inputs: null,
          outputs: null,
        },
      ],
    });
    render([sparse]);
    await userEvent.click(screen.getByRole('button', { name: /create-user/ }));
    await userEvent.click(await screen.findByRole('combobox', { name: 'Попытка шага' }));
    const options = await screen.findAllByRole('option');
    expect(options.map((option) => option.textContent)).toEqual(['Попытка 1']);
  });
});

describe('run timeline phases and identity', () => {
  it('separates an execution and a compensation of the same human label by phase and UUID', async () => {
    const compensation = step({
      ...twoAttempts,
      id: COMP_ID,
      phase: 'compensation',
      node_id: 'create-user',
      status: 'failed',
      attempt: 1,
      max_attempts: 1,
      attempts: [
        {
          id: 'c1',
          attempt: 1,
          max_attempts: 1,
          status: 'failed',
          started_at: '2026-10-01T09:06:00Z',
          finished_at: '2026-10-01T09:06:01Z',
          detail: 'undo failed',
          inputs: null,
          outputs: null,
        },
      ],
    });
    render([twoAttempts, compensation]);
    expect(screen.getByText('Исполнение')).toBeInTheDocument();
    expect(screen.getByText('Компенсация')).toBeInTheDocument();
    expect(screen.getAllByText('create-user')).toHaveLength(2);

    const rows = screen.getAllByRole('button', { name: /create-user/ });
    const compensationRow = rows[1];
    if (compensationRow === undefined) throw new Error('Compensation step is missing');
    await userEvent.click(compensationRow);
    await waitFor(() => {
      expect(runToolApiMocks.getRunStepLogs).toHaveBeenLastCalledWith(
        RUN,
        COMP_ID,
        expect.objectContaining({ attempt: 1 }),
        expect.anything(),
      );
    });
  });

  it('does not let a compensation overwrite the canvas status of its execution node', async () => {
    const compensation = step({
      ...twoAttempts,
      id: COMP_ID,
      phase: 'compensation',
      status: 'failed',
    });
    const { runGraphStatuses } = await import('./run-timeline-model');
    expect(runGraphStatuses([twoAttempts, compensation])).toEqual({ 'create-user': 'succeeded' });
  });
});

describe('run timeline unknown outcomes', () => {
  it('does not trust failure metadata or request journals from a malformed response without attempt rows', async () => {
    render(
      [
        step({
          ...twoAttempts,
          status: 'failed',
          attempt: 1,
          attempts: [],
          detail: 'Unproven summary failure',
        }),
      ],
      'failed',
    );
    await userEvent.click(screen.getByRole('button', { name: /create-user/ }));
    expect(screen.queryByText('Unproven summary failure')).not.toBeInTheDocument();
    expect(screen.getByText('Журнал шага не записан')).toBeVisible();
    expect(screen.queryByRole('combobox')).not.toBeInTheDocument();
    expect(runToolApiMocks.getRunStepLogs).not.toHaveBeenCalled();
    expect(runToolApiMocks.getRunToolResults).not.toHaveBeenCalled();
  });
  it.each([false, true])(
    'keeps the cleanup guard for a malformed response without attempt rows (%s)',
    async (cleaned) => {
      renderWithProviders(
        <RunTimeline
          runId={RUN}
          runStatus="succeeded"
          cleaned={cleaned}
          steps={[{ ...twoAttempts, attempt: 1, attempts: [] }]}
        />,
        { withSession: false },
      );
      await userEvent.click(screen.getByRole('button', { name: /create-user/ }));
      const message = cleaned ? 'Данные выполнения удалены.' : 'Журнал шага не записан';
      const absent = cleaned ? 'Журнал шага не записан' : 'Данные выполнения удалены.';
      expect(screen.getByText(message)).toBeVisible();
      expect(screen.queryByText(absent)).not.toBeInTheDocument();
      expect(runToolApiMocks.getRunStepLogs).not.toHaveBeenCalled();
      expect(runToolApiMocks.getRunToolResults).not.toHaveBeenCalled();
    },
  );

  it('labels an open attempt under a terminal run honestly and stops the active pulse', () => {
    const unknown = step({
      ...twoAttempts,
      status: 'running',
      attempt: 1,
      max_attempts: 1,
      attempts: [
        {
          id: 'u1',
          attempt: 1,
          max_attempts: 1,
          status: 'running',
          started_at: '2026-10-01T09:00:00Z',
          finished_at: null,
          detail: null,
          inputs: null,
          outputs: null,
        },
      ],
    });
    const view = render([unknown], 'failed');
    expect(screen.getByText('Исход попытки не записан')).toBeInTheDocument();
    const dot = view.container.querySelector('.rounded-full.ring-4');
    expect(dot?.className).not.toContain('animate-pulse');
  });

  it('shows a human attempt without an invented limit', async () => {
    const human = step({
      ...twoAttempts,
      max_attempts: null,
      attempts: twoAttempts.attempts.map((item) => ({ ...item, max_attempts: null })),
    });
    render([human]);
    await userEvent.click(screen.getByRole('button', { name: /create-user/ }));
    expect((await screen.findAllByText('Попытка 2')).length).toBeGreaterThan(0);
    expect(screen.queryByText(/лимит null/)).toBeNull();
  });
});

describe('run timeline compensation phase', () => {
  const compensation = (status: RunStep['status'], detail: string | null = null) =>
    step({
      ...twoAttempts,
      id: COMP_ID,
      phase: 'compensation',
      status,
      detail,
      attempts: [],
    });

  it('labels a successful compensation as restored, not as a completed action', () => {
    render([compensation('succeeded')], 'canceled');
    expect(screen.getByText('Компенсация')).toBeVisible();
    expect(screen.getByText('Восстановлено')).toBeVisible();
    expect(screen.queryByText('Выполнено')).not.toBeInTheDocument();
    expect(
      screen.queryByText('Шаг завершился ошибкой. Откройте его, чтобы проверить попытки и журнал.'),
    ).not.toBeInTheDocument();
  });

  it('keeps a failed compensation visible with its own consequence text', () => {
    render(
      [compensation('failed', 'Действие не завершилось: CompensationUnavailable')],
      'canceled',
    );
    expect(screen.getByText('Не удалось восстановить')).toBeVisible();
    expect(
      screen.getByText(
        'Компенсация не выполнена: внешний эффект действия может сохраниться. Подробности в журнале попытки.',
      ),
    ).toBeVisible();
    expect(
      screen.queryByText('Действие не завершилось: CompensationUnavailable'),
    ).not.toBeInTheDocument();
  });

  it('never reports an unfinished compensation under a stopped run as a known outcome', () => {
    render([compensation('running')], 'canceled');
    expect(screen.getByText('Восстановление не подтверждено')).toBeVisible();
    expect(screen.queryByText('Исход попытки не записан')).not.toBeInTheDocument();
    expect(screen.queryByText('Восстановлено')).not.toBeInTheDocument();
  });
});

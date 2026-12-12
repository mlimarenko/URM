import { useState } from 'react';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '@/api/http';
import type { RunStepLogPage } from '@/api';
import { createApiMock } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { StepLogPanel } from './step-log-panel';

const { getRunStepLogs } = vi.hoisted(() => ({ getRunStepLogs: vi.fn() }));

vi.mock('@/api', (importOriginal) => createApiMock(importOriginal, { getRunStepLogs }));

function logPage(overrides: Partial<RunStepLogPage> = {}): RunStepLogPage {
  const result = {
    items: [],
    has_more: false,
    next_after: null,
    attempt: 1,
    log_cleaned_at: null,
    output_cleaned_at: null,
    ...overrides,
  };
  return { ...result, next_after: result.next_after ?? result.items.at(-1)?.seq ?? null };
}

function logRow(seq: number, message: string, level = 'info') {
  return { seq, at: `2026-09-29T10:00:0${String(seq)}Z`, level, message, stream: 'log' };
}

function renderPanel(props: Partial<Parameters<typeof StepLogPanel>[0]> = {}) {
  return renderWithProviders(
    <StepLogPanel
      runId="run-1"
      stepId="be3832ce-040b-41eb-8b42-767b24c0d4b6"
      attempt={1}
      stepStatus="running"
      terminal={false}
      {...props}
    />,
  );
}

/** A finished attempt reports completion with polling disabled. */
async function expectFinishedStatus(): Promise<void> {
  expect(await screen.findByText('Завершено', undefined, { timeout: 4000 })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Пауза' })).toBeDisabled();
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
});

describe('step log panel fetching', () => {
  it('wraps level filters so all actions remain visible in a narrow panel', async () => {
    getRunStepLogs.mockResolvedValue(logPage());
    renderPanel();
    const filters = screen.getByRole('group', { name: 'Уровень записей' });
    expect(filters).toHaveClass('flex-wrap');
    await userEvent.click(screen.getByRole('button', { name: 'Ошибки' }));
    expect(screen.getByRole('button', { name: 'Ошибки' })).toHaveAttribute('aria-pressed', 'true');
  });
  it('shows and searches the stream and tool without executing output markup', async () => {
    getRunStepLogs.mockResolvedValue(
      logPage({
        items: [
          {
            ...logRow(1, '<b>tool output</b>'),
            stream: 'stderr',
            tool: 'fixture.command',
            provider: 'fixture.provider',
          },
          logRow(2, 'other output'),
        ],
      }),
    );
    renderPanel();
    expect(await screen.findByText('<b>tool output</b>')).toBeInTheDocument();
    expect(screen.getByText('stderr')).toBeInTheDocument();
    expect(screen.getByText('fixture.command')).toBeInTheDocument();
    expect(screen.getByText('fixture.provider')).toBeInTheDocument();
    await userEvent.type(
      screen.getByRole('textbox', { name: 'Поиск по загруженному журналу' }),
      'FIXTURE.COMMAND',
    );
    expect(screen.queryByText('other output')).toBeNull();
    expect(screen.getByText('<b>tool output</b>')).toBeInTheDocument();
  });
  it('appends pages through the cursor and deduplicates replayed rows by seq', async () => {
    const first = logPage({
      items: [logRow(1, 'line-1'), logRow(2, 'line-2')],
      has_more: true,
      next_after: 2,
    });
    const second = logPage({ items: [logRow(2, 'line-2'), logRow(3, 'line-3')] });
    getRunStepLogs.mockImplementation((_runId, _step, query: { after?: number }) =>
      Promise.resolve(query.after === undefined ? first : second),
    );

    renderPanel();

    expect(await screen.findByText('line-1')).toBeInTheDocument();
    expect(await screen.findByText('line-3')).toBeInTheDocument();
    expect(screen.getAllByText('line-2')).toHaveLength(1);
    expect(getRunStepLogs).toHaveBeenNthCalledWith(
      1,
      'run-1',
      'be3832ce-040b-41eb-8b42-767b24c0d4b6',
      { attempt: 1, limit: 200 },
      expect.anything(),
    );
    expect(getRunStepLogs).toHaveBeenNthCalledWith(
      2,
      'run-1',
      'be3832ce-040b-41eb-8b42-767b24c0d4b6',
      { attempt: 1, limit: 200, after: 2 },
      expect.anything(),
    );
  });

  it('shows an empty state when the attempt has no records', async () => {
    getRunStepLogs.mockResolvedValue(logPage());
    renderPanel();
    expect(await screen.findByText('Записей в журнале нет.')).toBeInTheDocument();
  });

  it('removes accumulated logs when a cleanup page arrives instead of rendering no output', async () => {
    getRunStepLogs
      .mockResolvedValueOnce(logPage({ items: [logRow(1, 'retained-line')] }))
      .mockResolvedValue(
        logPage({
          log_cleaned_at: '2026-10-07T12:00:00Z',
          output_cleaned_at: '2026-10-07T12:00:00Z',
        }),
      );
    renderPanel();
    await screen.findByText('retained-line');
    await userEvent.click(screen.getByRole('button', { name: 'Пауза' }));
    await userEvent.click(screen.getByRole('button', { name: 'Продолжить' }));
    expect(await screen.findByText('Журнал и вывод stdout/stderr удалены.')).toBeInTheDocument();
    expect(screen.queryByText('retained-line')).not.toBeInTheDocument();
    expect(screen.queryByText('Записей в журнале нет.')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Пауза' })).toBeDisabled();
  });

  it.each([
    [
      'log-only',
      '2026-11-04T17:00:00Z',
      null,
      ['stdout retained', 'stderr retained'],
      ['log removed'],
      'Записи log удалены.',
    ],
    [
      'output-only',
      null,
      '2026-11-04T17:00:00Z',
      ['log removed'],
      ['stdout retained', 'stderr retained'],
      'Вывод stdout/stderr удален.',
    ],
  ] as const)(
    'purges %s rows from an open panel and keeps the other stream through refetch',
    async (_name, logAt, outputAt, kept, removed, label) => {
      const original = logPage({
        items: [
          logRow(1, 'log removed'),
          { ...logRow(2, 'stdout retained'), stream: 'stdout' },
          { ...logRow(3, 'stderr retained'), stream: 'stderr' },
        ],
      });
      getRunStepLogs
        .mockResolvedValueOnce(original)
        .mockResolvedValueOnce(logPage({ log_cleaned_at: logAt, output_cleaned_at: outputAt }))
        .mockResolvedValue(original);
      renderPanel();
      await screen.findByText('log removed');
      await userEvent.click(screen.getByRole('button', { name: 'Пауза' }));
      await userEvent.click(screen.getByRole('button', { name: 'Продолжить' }));
      await screen.findByText(label);
      for (const text of kept) expect(screen.getByText(text)).toBeInTheDocument();
      for (const text of removed) expect(screen.queryByText(text)).not.toBeInTheDocument();
      expect(
        screen.getByText(`Строки: ${String(kept.length)} из ${String(kept.length)}`),
      ).toBeInTheDocument();
      expect(screen.queryByText('Записей в журнале нет.')).not.toBeInTheDocument();
      expect(screen.queryByText('Данные выполнения удалены.')).not.toBeInTheDocument();
      await userEvent.click(screen.getByRole('button', { name: 'Пауза' }));
      await userEvent.click(screen.getByRole('button', { name: 'Продолжить' }));
      await waitFor(() => {
        expect(getRunStepLogs).toHaveBeenCalledTimes(3);
      });
      for (const text of kept) expect(screen.getByText(text)).toBeInTheDocument();
      for (const text of removed) expect(screen.queryByText(text)).not.toBeInTheDocument();
      expect(screen.getByText(label)).toBeInTheDocument();
    },
  );

  it('distinguishes a removed log-only stream from a log that was always empty', async () => {
    getRunStepLogs.mockResolvedValue(logPage({ log_cleaned_at: '2026-11-04T17:00:00Z' }));
    renderPanel();
    expect(await screen.findByText('Записи log удалены.')).toBeInTheDocument();
    expect(screen.queryByText('Записей в журнале нет.')).not.toBeInTheDocument();
  });

  it('does not claim to be connected before the first response', () => {
    getRunStepLogs.mockImplementation(() => new Promise(() => undefined));
    renderPanel();
    expect(screen.getByText('Подключение…')).toBeInTheDocument();
    expect(screen.queryByText('Подключено')).toBeNull();
  });

  it('finishes an empty past attempt and disables polling', async () => {
    getRunStepLogs.mockResolvedValue(logPage());
    renderPanel({ attempt: 1, terminal: true });
    await expectFinishedStatus();
  });

  it('keeps loaded rows during a transient error and resumes from the cursor', async () => {
    getRunStepLogs
      .mockResolvedValueOnce(logPage({ items: [logRow(1, 'saved-line')] }))
      .mockRejectedValueOnce(new ApiError(503, 'private backend error'))
      .mockResolvedValue(logPage({ items: [logRow(2, 'reconnected-line')] }));
    renderPanel();
    await screen.findByText('saved-line');
    await userEvent.click(screen.getByRole('button', { name: 'Пауза' }));
    await userEvent.click(screen.getByRole('button', { name: 'Продолжить' }));
    await screen.findByText('Ошибка соединения');
    expect(screen.getByText('saved-line')).toBeInTheDocument();
    expect(screen.queryByText('private backend error')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Повторить' }));
    await screen.findByText('reconnected-line');
    expect(screen.getByText('saved-line')).toBeInTheDocument();
    expect(getRunStepLogs).toHaveBeenLastCalledWith(
      'run-1',
      'be3832ce-040b-41eb-8b42-767b24c0d4b6',
      { attempt: 1, limit: 200, after: 1 },
      expect.anything(),
    );
  });

  it('localizes log metadata without changing the message', async () => {
    getRunStepLogs.mockResolvedValue(
      logPage({ items: [logRow(1, '<script>not executable</script>', 'warning')] }),
    );
    renderPanel();
    expect(await screen.findByText('<script>not executable</script>')).toBeInTheDocument();
    expect(screen.getByText('Предупреждение')).toBeInTheDocument();
    expect(screen.queryByText('WARNING')).toBeNull();
  });

  it.each([401, 403])('hides previously loaded rows after HTTP %s', async (status) => {
    getRunStepLogs
      .mockResolvedValueOnce(logPage({ items: [logRow(1, 'restricted-line')] }))
      .mockRejectedValue(new ApiError(status, 'permission failure'));
    renderPanel();
    await screen.findByText('restricted-line');
    await userEvent.click(screen.getByRole('button', { name: 'Пауза' }));
    await userEvent.click(screen.getByRole('button', { name: 'Продолжить' }));
    await screen.findByText('Ошибка соединения');
    expect(screen.queryByText('restricted-line')).toBeNull();
    expect(screen.queryByText('Обновление прервано. Загруженные строки сохранены.')).toBeNull();
    expect(screen.getByText('Строки: 0 из 0')).toBeInTheDocument();
  });

  it('finishes a past attempt even when the run has moved on', async () => {
    getRunStepLogs.mockResolvedValue(logPage({ items: [logRow(1, 'past-attempt-line')] }));
    renderPanel({ attempt: 1, terminal: true });
    expect(await screen.findByText('past-attempt-line')).toBeInTheDocument();
    await expectFinishedStatus();
  });

  it('does not offer polling for a planned step', () => {
    renderPanel({ stepStatus: 'planned' });
    expect(screen.getByText('Не начат')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Пауза' })).toBeDisabled();
    expect(getRunStepLogs).not.toHaveBeenCalled();
  });

  it('filters by level and searches loaded text', async () => {
    getRunStepLogs.mockResolvedValue(
      logPage({
        items: [
          logRow(1, 'connected to directory'),
          logRow(2, 'replicas lag behind', 'warn'),
          logRow(3, 'write failed: timeout', 'error'),
        ],
      }),
    );
    renderPanel();
    expect(await screen.findByText('connected to directory')).toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: 'Ошибки' }));
    expect(screen.getByText('write failed: timeout')).toBeInTheDocument();
    expect(screen.queryByText('connected to directory')).toBeNull();

    await userEvent.click(screen.getByRole('button', { name: 'Все' }));
    await userEvent.type(screen.getByLabelText('Поиск по загруженному журналу'), 'replicas');
    expect(screen.getByText('replicas lag behind')).toBeInTheDocument();
    expect(screen.queryByText('connected to directory')).toBeNull();
  });

  it('pauses polling and resumes with a fresh request', async () => {
    getRunStepLogs.mockResolvedValue(logPage({ items: [logRow(1, 'line-1')] }));
    renderPanel();
    await screen.findByText('line-1');
    const initialCalls = getRunStepLogs.mock.calls.length;

    await userEvent.click(screen.getByRole('button', { name: 'Пауза' }));
    expect(screen.getByRole('button', { name: 'Продолжить' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Продолжить' }));

    await waitFor(() => {
      expect(getRunStepLogs.mock.calls.length).toBeGreaterThan(initialCalls);
    });
  });

  it('shows a connection error and recovers on retry', async () => {
    getRunStepLogs
      .mockRejectedValueOnce(new ApiError(500, 'boom'))
      .mockResolvedValue(logPage({ items: [logRow(1, 'line-1')] }));
    renderPanel();

    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(screen.getByText('Ошибка соединения')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Повторить' }));
    expect(await screen.findByText('line-1')).toBeInTheDocument();
    expect(screen.queryByText('Ошибка соединения')).toBeNull();
  });

  it('drains one final batch that arrives just after the step turns terminal', async () => {
    getRunStepLogs
      .mockResolvedValueOnce(logPage({ items: [logRow(1, 'line-1')] }))
      .mockResolvedValueOnce(logPage({ items: [logRow(1, 'line-1'), logRow(2, 'late-line')] }));
    renderPanel({ stepStatus: 'succeeded', terminal: true });

    expect(await screen.findByText('line-1')).toBeInTheDocument();
    expect(await screen.findByText('late-line', undefined, { timeout: 4000 })).toBeInTheDocument();
    expect(await screen.findByText('Завершено')).toBeInTheDocument();
  });
});

describe('step log panel reopening', () => {
  it('shows loading rather than an empty log when reopening a warm query', async () => {
    getRunStepLogs.mockResolvedValueOnce(logPage({ items: [logRow(1, 'cached-line')] }));
    function ReopenHarness() {
      const [open, setOpen] = useState(true);
      return (
        <>
          <button
            onClick={() => {
              setOpen((value) => !value);
            }}
          >
            Toggle log
          </button>
          {open ? (
            <StepLogPanel
              runId="run-1"
              stepId="be3832ce-040b-41eb-8b42-767b24c0d4b6"
              attempt={1}
              stepStatus="running"
              terminal={false}
            />
          ) : null}
        </>
      );
    }
    renderWithProviders(<ReopenHarness />);
    await screen.findByText('cached-line');
    await userEvent.click(screen.getByRole('button', { name: 'Toggle log' }));
    getRunStepLogs.mockImplementation(() => new Promise(() => undefined));
    await userEvent.click(screen.getByRole('button', { name: 'Toggle log' }));
    expect(screen.queryByText('Записей в журнале нет.')).toBeNull();
    expect(screen.getByText('Подключение…')).toBeInTheDocument();
    expect(screen.getByTestId('step-log-panel').querySelector('[aria-busy="true"]')).not.toBeNull();
  });
});

import '@/test/run-tool-mocks';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { RunToolResultPage, RunToolResultSummary } from '@/api';
import { ApiError } from '@/api/http';
import { renderWithProviders } from '@/test/render';
import { runToolApiMocks } from '@/test/test-doubles';
import { ToolResultPanel } from './tool-result-panel';

const RUN = 'ed8bfc6b-67f4-4ff3-b145-93ba59cc9a61';
const STEP = '3f1c2a90-5d4e-4f6a-9b0c-1e2f3a4b5c6d';
function result(overrides: Partial<RunToolResultSummary> = {}): RunToolResultSummary {
  return {
    invocation: 1,
    tool: 'trusted.fixture',
    provider: 'fixture.provider',
    started_at: '2026-09-30T10:00:00Z',
    finished_at: '2026-09-30T10:00:01Z',
    outcome: 'completed',
    exit_code: 0,
    stdout_bytes: 19,
    stderr_bytes: 0,
    stdout_truncated: false,
    stderr_truncated: false,
    stdout_line_split: false,
    stderr_line_split: false,
    redaction_gap: false,
    capture_errors: [],
    artifacts: [],
    ...overrides,
  };
}
function page(items = [result()], cleaned_at: string | null = null): RunToolResultPage {
  return { run_id: RUN, step_id: STEP, attempt: 2, cleaned_at, items };
}
function renderPanel(props: Partial<Parameters<typeof ToolResultPanel>[0]> = {}) {
  return renderWithProviders(
    <ToolResultPanel
      runId={RUN}
      stepId={STEP}
      stepName="inspect"
      attempt={2}
      runStatus="succeeded"
      {...props}
    />,
    { withSession: false },
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  runToolApiMocks.permissions = ['runs.read', 'runs.tools.cleanup'];
  runToolApiMocks.getRunToolResults.mockResolvedValue(page());
  runToolApiMocks.cleanupRunToolResults.mockResolvedValue(undefined);
  localStorage.setItem('urm.language', 'ru');
});

describe('tool result history', () => {
  it('labels a nonzero exit as a failure, not a successful completion', async () => {
    runToolApiMocks.getRunToolResults.mockResolvedValue(page([result({ exit_code: 7 })]));
    renderPanel();
    expect(await screen.findByText('Завершён с ошибкой')).toBeInTheDocument();
    expect(screen.getByText('Код выхода: 7')).toBeInTheDocument();
    expect(screen.queryByText('Завершён')).not.toBeInTheDocument();
  });
  it('shows typed metadata, flags and persisted byte sizes, not raw capture errors', async () => {
    runToolApiMocks.getRunToolResults.mockResolvedValue(
      page([
        result({
          outcome: 'timed_out',
          exit_code: -9,
          stdout_truncated: true,
          stdout_line_split: true,
          capture_errors: ['stdout_read_failed'],
        }),
      ]),
    );
    renderPanel();
    await screen.findByText('trusted.fixture');
    expect(screen.getByText('Превышен срок выполнения')).toBeInTheDocument();
    expect(screen.getByText('Код выхода: -9')).toBeInTheDocument();
    expect(screen.getByText('19 байт')).toBeInTheDocument();
    expect(screen.getByText('Вывод обрезан')).toBeInTheDocument();
    expect(screen.getByText('Длинные строки разделены в журнале')).toBeInTheDocument();
    expect(screen.getByText('Ошибки захвата: 1')).toBeInTheDocument();
    expect(screen.queryByText('stdout_read_failed')).not.toBeInTheDocument();
    expect(runToolApiMocks.getRunToolResults).toHaveBeenCalledWith(
      RUN,
      STEP,
      { attempt: 2 },
      expect.anything(),
    );
  });

  it.each(['canceled', 'launch_failed'] as const)(
    'does not invent an exit code for %s',
    async (outcome) => {
      runToolApiMocks.getRunToolResults.mockResolvedValue(
        page([result({ outcome, exit_code: null })]),
      );
      renderPanel();
      await screen.findByText('trusted.fixture');
      expect(screen.queryByText(/Код выхода:/)).not.toBeInTheDocument();
    },
  );

  it('does not claim no tools were executed when no results were saved', async () => {
    runToolApiMocks.getRunToolResults.mockResolvedValue(page([]));
    renderPanel();
    expect(await screen.findByText('Сохранённых результатов нет.')).toBeInTheDocument();
  });

  it('shows the durable cleaned state distinctly from an empty attempt', async () => {
    runToolApiMocks.getRunToolResults.mockResolvedValue(page([], '2026-09-30T11:00:00Z'));
    renderPanel();
    expect(await screen.findByText('Результаты этой попытки удалены вручную.')).toBeInTheDocument();
    expect(screen.getByRole('status').tagName).toBe('OUTPUT');
    expect(
      screen.queryByRole('button', { name: 'Удалить результаты попытки' }),
    ).not.toBeInTheDocument();
  });

  it.each([401, 403])('hides previously fetched metadata after HTTP %s', async (status) => {
    renderPanel();
    await screen.findByText('trusted.fixture');
    runToolApiMocks.getRunToolResults.mockRejectedValue(
      new ApiError(status, 'private server diagnostic'),
    );
    await userEvent.click(screen.getByRole('button', { name: 'Обновить результаты' }));
    await waitFor(() => {
      expect(screen.queryByText('trusted.fixture')).not.toBeInTheDocument();
    });
    expect(screen.queryByText('private server diagnostic')).not.toBeInTheDocument();
  });

  it('renders tool markup as text, never HTML', async () => {
    runToolApiMocks.getRunToolResults.mockResolvedValue(
      page([result({ tool: '<img src=x onerror=alert(1)>' })]),
    );
    const view = renderPanel();
    expect(await screen.findByText('<img src=x onerror=alert(1)>')).toBeInTheDocument();
    expect(view.container.querySelector('img')).toBeNull();
  });
});

describe('tool output download', () => {
  it('downloads binary artifacts on demand and renders unavailable reasons without links', async () => {
    const createUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:artifact');
    const revokeUrl = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);
    const names: string[] = [];
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      names.push(this.download);
    });
    runToolApiMocks.getRunToolResults.mockResolvedValue(
      page([
        result({
          artifacts: [
            {
              state: 'captured',
              ordinal: 1,
              name: '<img src=x>.pdf',
              bytes: 256,
              sha256: 'a'.repeat(64),
            },
            { state: 'unavailable', ordinal: 2, name: 'private.zip', reason: 'sensitive_content' },
          ],
        }),
      ]),
    );
    runToolApiMocks.downloadRunToolArtifact.mockResolvedValue(new Blob([new Uint8Array([0, 255])]));
    try {
      const view = renderPanel();
      expect(await screen.findByText('<img src=x>.pdf')).toBeInTheDocument();
      expect(view.container.querySelector('img')).toBeNull();
      expect(screen.getByText('256 байт')).toBeInTheDocument();
      expect(screen.getByText('Файл скрыт: обнаружен секрет')).toBeInTheDocument();
      expect(runToolApiMocks.downloadRunToolArtifact).not.toHaveBeenCalled();
      expect(
        screen.queryByRole('button', { name: /Скачать файл.*private.zip/ }),
      ).not.toBeInTheDocument();
      await userEvent.click(screen.getByRole('button', { name: 'Скачать файл «<img src=x>.pdf»' }));
      expect(runToolApiMocks.downloadRunToolArtifact).toHaveBeenCalledExactlyOnceWith(
        RUN,
        STEP,
        1,
        1,
        {
          attempt: 2,
        },
        expect.any(AbortSignal),
      );
      expect(names).toEqual([`tool-artifact-${RUN}-a2-i1-1.bin`]);
      expect(revokeUrl).toHaveBeenCalledWith('blob:artifact');
    } finally {
      createUrl.mockRestore();
      revokeUrl.mockRestore();
      click.mockRestore();
    }
  });

  it.each([401, 403, 410])('hides artifact metadata on a download HTTP %s', async (status) => {
    runToolApiMocks.getRunToolResults.mockResolvedValue(
      page([
        result({
          artifacts: [
            { state: 'captured', ordinal: 1, name: 'report.zip', bytes: 0, sha256: 'a'.repeat(64) },
          ],
        }),
      ]),
    );
    runToolApiMocks.downloadRunToolArtifact.mockRejectedValue(
      new ApiError(status, 'private server error'),
    );
    renderPanel();
    const download = await screen.findByRole('button', { name: 'Скачать файл «report.zip»' });
    if (status === 410)
      runToolApiMocks.getRunToolResults.mockResolvedValue(page([], '2026-09-30T11:00:00Z'));
    await userEvent.click(download);
    await waitFor(() => {
      expect(screen.queryByText('report.zip')).not.toBeInTheDocument();
    });
    expect(screen.queryByText('private server error')).not.toBeInTheDocument();
  });

  it('fetches only the selected stream and uses a constant-derived filename', async () => {
    const createUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:bounded-output');
    const revokeUrl = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);
    const clicked: { href: string; download: string }[] = [];
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      clicked.push({ href: this.href, download: this.download });
    });
    runToolApiMocks.downloadRunToolOutput.mockResolvedValue(new Blob(['[redacted]\n']));
    try {
      renderPanel();
      await screen.findByText('trusted.fixture');
      await userEvent.click(screen.getByRole('button', { name: /Скачать stdout/ }));
      await waitFor(() => {
        expect(clicked).toHaveLength(1);
      });
      expect(runToolApiMocks.downloadRunToolOutput).toHaveBeenCalledWith(
        RUN,
        STEP,
        1,
        {
          attempt: 2,
          stream: 'stdout',
        },
        expect.any(AbortSignal),
      );
      expect(clicked[0]?.download).toBe(`urm-${RUN}-a2-i1-stdout.txt`);
      expect(revokeUrl).toHaveBeenCalledWith('blob:bounded-output');
    } finally {
      createUrl.mockRestore();
      revokeUrl.mockRestore();
      click.mockRestore();
    }
  });

  it('withholds downloads when the redaction guarantee has a gap', async () => {
    runToolApiMocks.getRunToolResults.mockResolvedValue(page([result({ redaction_gap: true })]));
    renderPanel();
    await screen.findByText('trusted.fixture');
    expect(screen.getByRole('button', { name: /Скачать stdout/ })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Скачать stderr/ })).toBeDisabled();
    expect(
      screen.getByText('Вывод скрыт: безопасное маскирование не подтверждено.'),
    ).toBeInTheDocument();
  });

  it('cancels a racing download and never saves its bytes after the panel unmounts', async () => {
    let complete: (blob: Blob) => void = () => {
      throw new Error('download not started');
    };
    runToolApiMocks.downloadRunToolOutput.mockImplementation(
      () =>
        new Promise<Blob>((resolve) => {
          complete = resolve;
        }),
    );
    const createUrl = vi.spyOn(URL, 'createObjectURL');
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, 'click')
      .mockImplementation(() => undefined);
    try {
      const view = renderPanel();
      await screen.findByText('trusted.fixture');
      await userEvent.click(screen.getByRole('button', { name: /Скачать stdout/ }));
      const signal = runToolApiMocks.downloadRunToolOutput.mock.calls[0]?.[4] as AbortSignal;
      expect(signal.aborted).toBe(false);
      view.unmount();
      expect(signal.aborted).toBe(true);
      await act(async () => {
        complete(new Blob(['old retained bytes']));
        await Promise.resolve();
      });
      expect(createUrl).not.toHaveBeenCalled();
      expect(click).not.toHaveBeenCalled();
    } finally {
      createUrl.mockRestore();
      click.mockRestore();
    }
  });

  it('marks stale downloads as cleaned after HTTP 410 instead of serving retained data', async () => {
    runToolApiMocks.downloadRunToolOutput.mockRejectedValue(
      new ApiError(410, 'private cleanup details'),
    );
    renderPanel();
    await screen.findByText('trusted.fixture');
    runToolApiMocks.getRunToolResults.mockResolvedValue(page([], '2026-09-30T11:00:00Z'));
    await userEvent.click(screen.getByRole('button', { name: /Скачать stderr/ }));
    expect(await screen.findByText('Результаты этой попытки удалены вручную.')).toBeInTheDocument();
    expect(screen.queryByText('trusted.fixture')).not.toBeInTheDocument();
    expect(screen.queryByText('private cleanup details')).not.toBeInTheDocument();
  });
});

describe('manual tool result cleanup', () => {
  it('requires permission and a finished run', async () => {
    runToolApiMocks.permissions = ['runs.read'];
    const view = renderPanel();
    await screen.findByText('trusted.fixture');
    expect(
      screen.queryByRole('button', { name: 'Удалить результаты попытки' }),
    ).not.toBeInTheDocument();
    view.unmount();
    runToolApiMocks.permissions = ['runs.read', 'runs.tools.cleanup'];
    renderPanel({ runStatus: 'running' });
    await screen.findByText('trusted.fixture');
    expect(screen.getByRole('button', { name: 'Удалить результаты попытки' })).toBeDisabled();
    expect(runToolApiMocks.cleanupRunToolResults).not.toHaveBeenCalled();
  });

  it('cancels without a mutation and deletes only after the exact run ID is confirmed', async () => {
    renderPanel();
    await screen.findByText('trusted.fixture');
    const open = screen.getByRole('button', { name: 'Удалить результаты попытки' });
    await userEvent.click(open);
    let dialog = screen.getByRole('dialog');
    expect(
      within(dialog).getByRole('button', { name: 'Удалить результаты попытки' }),
    ).toBeDisabled();
    await userEvent.click(within(dialog).getByRole('button', { name: 'Отмена' }));
    expect(runToolApiMocks.cleanupRunToolResults).not.toHaveBeenCalled();
    await userEvent.click(open);
    dialog = screen.getByRole('dialog');
    await userEvent.type(within(dialog).getByRole('textbox'), RUN);
    runToolApiMocks.getRunToolResults.mockResolvedValue(page([], '2026-09-30T11:00:00Z'));
    await userEvent.click(
      within(dialog).getByRole('button', { name: 'Удалить результаты попытки' }),
    );
    expect(await screen.findByText('Результаты этой попытки удалены вручную.')).toBeInTheDocument();
    expect(runToolApiMocks.cleanupRunToolResults).toHaveBeenCalledExactlyOnceWith(RUN, STEP, {
      attempt: 2,
    });
    expect(screen.queryByText('trusted.fixture')).not.toBeInTheDocument();
  });

  it('shows a localized failure without claiming results were deleted', async () => {
    runToolApiMocks.cleanupRunToolResults.mockRejectedValue(
      new ApiError(409, 'private race details'),
    );
    renderPanel();
    await screen.findByText('trusted.fixture');
    await userEvent.click(screen.getByRole('button', { name: 'Удалить результаты попытки' }));
    const dialog = screen.getByRole('dialog');
    await userEvent.type(within(dialog).getByRole('textbox'), RUN);
    await userEvent.click(
      within(dialog).getByRole('button', { name: 'Удалить результаты попытки' }),
    );
    expect(await screen.findByText(/Не удалось удалить результаты/)).toBeInTheDocument();
    expect(screen.getByText('trusted.fixture')).toBeInTheDocument();
    expect(screen.queryByText('private race details')).not.toBeInTheDocument();
  });
});

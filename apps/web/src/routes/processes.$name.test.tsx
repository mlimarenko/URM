import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { demoProcessBody } from '@/test/process-fixtures';
import { renderRoutePage } from '@/test/render-route';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ApiError, type ProcessBody } from '@/api';
import { useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { beforeEach, expect, it, vi } from 'vitest';
import * as RouteModule from './processes.$name';

const {
  getTemplate,
  listSchedules,
  listRuns,
  publishTemplate,
  updateTemplate,
  previewTemplatePins,
  search,
} = vi.hoisted(() => {
  const search: Record<string, unknown> = {};
  return {
    getTemplate: vi.fn(),
    listSchedules: vi.fn(),
    listRuns: vi.fn(),
    publishTemplate: vi.fn(),
    updateTemplate: vi.fn(),
    previewTemplatePins: vi.fn(),
    search,
  };
});
vi.mock('@tanstack/react-router', () =>
  createRouterMock({ pathname: '/processes/demo', params: { name: 'demo' }, search }),
);
vi.mock('@/api', (original) =>
  createApiMock(original, {
    getTemplate,
    listSchedules,
    listRuns,
    publishTemplate,
    updateTemplate,
    previewTemplatePins,
  }),
);
vi.mock('@/components/urm/app-shell', () => appShellMock);
vi.mock('@/components/urm/canvas/canvas-workspace', () => ({
  ProcessWorkspace: WorkspaceFixture,
}));
function WorkspaceFixture({
  body,
  readOnly,
  onSave,
  onDirtyChange,
  parentPublished,
  newDraft,
  executionManifest,
}: {
  body: ProcessBody;
  readOnly?: boolean;
  onSave?: (body: ProcessBody) => void;
  onDirtyChange?: (dirty: boolean) => void;
  parentPublished?: boolean;
  newDraft?: boolean;
  executionManifest?: unknown;
}) {
  const [text, setText] = useState('');
  const client = useQueryClient();
  return (
    <div
      data-testid="workspace"
      data-readonly={String(Boolean(readOnly))}
      data-body={JSON.stringify(body)}
      data-parent-published={String(Boolean(parentPublished))}
      data-new-draft={String(Boolean(newDraft))}
      data-manifest={JSON.stringify(executionManifest)}
    >
      <input
        aria-label="Правка"
        value={text}
        onChange={(event) => {
          setText(event.target.value);
          onDirtyChange?.(true);
        }}
      />
      <button onClick={() => onSave?.(body)}>Сохранить fixture</button>
      <button
        onClick={() => {
          void client.invalidateQueries({ queryKey: ['templates', 'demo'] });
        }}
      >
        Обновить fixture
      </button>
    </div>
  );
}
const current = () => ({
  name: 'demo',
  revision: 7,
  published: false,
  body: demoProcessBody(),
  execution_manifest: null,
  updated_at: '2026-01-01T00:00:00Z',
});

it('requests a page of runs scoped to the process', async () => {
  getTemplate.mockResolvedValue(current());
  renderRoutePage(RouteModule);
  await waitFor(() => {
    expect(listRuns).toHaveBeenCalledWith({
      workflow_type: 'urm.run-template',
      template_name: 'demo',
      filters: undefined,
      limit: 25,
      offset: 0,
    });
  });
});

it('previews and confirms the exact fingerprint; dirty graph disables refresh', async () => {
  const fingerprint = 'a'.repeat(64);
  getTemplate.mockResolvedValue({ ...current(), published: true });
  previewTemplatePins.mockResolvedValue({
    revision: 7,
    changed: true,
    candidate_fingerprint: fingerprint,
  });
  publishTemplate.mockResolvedValue({ ...current(), published: true, revision: 8 });
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByText('Закреплённые зависимости'));
  await userEvent.click(screen.getByRole('button', { name: 'Проверить зависимости' }));
  expect(await screen.findByText(/не означает несовместимость/)).toBeVisible();
  expect(publishTemplate).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('button', { name: 'Обновить закрепления' }));
  expect(screen.getAllByText(new RegExp(fingerprint)).length).toBeGreaterThan(0);
  await userEvent.click(screen.getByRole('button', { name: 'Подтвердить обновление' }));
  await waitFor(() => {
    expect(publishTemplate).toHaveBeenCalledWith('demo', 7, {
      refresh_pins: true,
      expected_manifest_fingerprint: fingerprint,
    });
  });
  await userEvent.type(screen.getByRole('textbox', { name: 'Правка' }), 'edit');
  expect(screen.getByRole('button', { name: 'Проверить зависимости' })).toBeDisabled();
});

it('reports current and catalog errors without writing', async () => {
  getTemplate.mockResolvedValue({ ...current(), published: true });
  previewTemplatePins
    .mockResolvedValueOnce({ revision: 7, changed: false, candidate_fingerprint: 'b'.repeat(64) })
    .mockRejectedValueOnce(new Error('private database detail'));
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByText('Закреплённые зависимости'));
  await userEvent.click(screen.getByRole('button', { name: 'Проверить зависимости' }));
  expect(await screen.findByText(/соответствуют текущему каталогу/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Обновить закрепления' })).toBeDisabled();
  await userEvent.click(screen.getByRole('button', { name: 'Проверить зависимости' }));
  expect(await screen.findByText(/Не удалось проверить зависимости/)).toBeVisible();
  expect(screen.queryByText('private database detail')).not.toBeInTheDocument();
  expect(publishTemplate).not.toHaveBeenCalled();
});

it('does not reuse a preview after a newer revision arrives', async () => {
  getTemplate.mockResolvedValue({ ...current(), published: true });
  previewTemplatePins.mockResolvedValue({
    revision: 7,
    changed: true,
    candidate_fingerprint: 'd'.repeat(64),
  });
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByText('Закреплённые зависимости'));
  await userEvent.click(screen.getByRole('button', { name: 'Проверить зависимости' }));
  await userEvent.click(await screen.findByRole('button', { name: 'Обновить закрепления' }));
  getTemplate.mockResolvedValue({ ...current(), published: true, revision: 8 });
  await userEvent.keyboard('{Escape}');
  await userEvent.click(screen.getByRole('button', { name: 'Обновить fixture' }));
  await waitFor(() => {
    expect(getTemplate).toHaveBeenCalledTimes(2);
  });
  expect(screen.queryByRole('button', { name: 'Обновить закрепления' })).not.toBeInTheDocument();
  expect(publishTemplate).not.toHaveBeenCalled();
});

it('keeps graph edits made during a rejected refresh', async () => {
  getTemplate.mockResolvedValue({ ...current(), published: true });
  previewTemplatePins.mockResolvedValue({
    revision: 7,
    changed: true,
    candidate_fingerprint: 'c'.repeat(64),
  });
  let rejectRefresh: (error: Error) => void = () => {
    throw new Error('refresh not started');
  };
  publishTemplate.mockImplementation(
    () =>
      new Promise((_resolve, reject) => {
        rejectRefresh = reject;
      }),
  );
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByText('Закреплённые зависимости'));
  await userEvent.click(screen.getByRole('button', { name: 'Проверить зависимости' }));
  await userEvent.click(await screen.findByRole('button', { name: 'Обновить закрепления' }));
  await userEvent.click(screen.getByRole('button', { name: 'Подтвердить обновление' }));
  await userEvent.type(screen.getByRole('textbox', { name: 'Правка' }), 'my edits');
  rejectRefresh(new ApiError(409, 'private conflict'));
  await waitFor(() => {
    expect(screen.getByText(/Ваши правки остались в редакторе/)).toBeVisible();
  });
  expect(screen.getByRole('textbox', { name: 'Правка' })).toHaveValue('my edits');
});
beforeEach(() => {
  vi.resetAllMocks();
  delete search.filters;
  localStorage.setItem('urm.language', 'ru');
  getTemplate.mockResolvedValue(current());
  listSchedules.mockResolvedValue([]);
  listRuns.mockResolvedValue({ items: [], total: 0, limit: 20, offset: 0 });
});

it('sends the mode filter in a process-scoped runs request', async () => {
  search.filters = '{"mode":{"values":["dry_run"]}}';
  renderRoutePage(RouteModule);
  await waitFor(() => {
    expect(listRuns).toHaveBeenCalledWith(
      expect.objectContaining({ template_name: 'demo', filters: search.filters }),
    );
  });
});

it('edits a published current process directly, saving its concurrency token and clearing publication', async () => {
  getTemplate.mockResolvedValue({ ...current(), published: true });
  updateTemplate.mockImplementation(() => {
    const saved = { ...current(), revision: 8 };
    getTemplate.mockResolvedValue(saved);
    return Promise.resolve(saved);
  });
  renderRoutePage(RouteModule);
  expect(await screen.findByTestId('workspace')).toHaveAttribute('data-readonly', 'false');
  await userEvent.type(screen.getByRole('textbox', { name: 'Правка' }), 'edit');
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить fixture' }));
  await waitFor(() => {
    expect(updateTemplate).toHaveBeenCalledWith('demo', current().body, 7);
  });
  expect(await screen.findByRole('button', { name: 'Опубликовать' })).toBeEnabled();
  expect(screen.queryByText('Версии')).not.toBeInTheDocument();
  expect(screen.queryByText('Новая версия')).not.toBeInTheDocument();
});

it('passes the published parent manifest to its workspace', async () => {
  const manifest = { state: 'pinned', subflows: { child: { template_revision: 3 } } };
  getTemplate.mockResolvedValue({ ...current(), published: true, execution_manifest: manifest });
  renderRoutePage(RouteModule);
  const workspace = await screen.findByTestId('workspace');
  expect(workspace).toHaveAttribute('data-parent-published', 'true');
  expect(workspace).toHaveAttribute('data-manifest', JSON.stringify(manifest));
});

it('publishes only the saved current revision', async () => {
  publishTemplate.mockImplementation(() => {
    const saved = { ...current(), revision: 8, published: true };
    getTemplate.mockResolvedValue(saved);
    return Promise.resolve(saved);
  });
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByRole('button', { name: 'Опубликовать' }));
  await waitFor(() => {
    expect(publishTemplate).toHaveBeenCalledWith('demo', 7);
  });
  expect(await screen.findByRole('button', { name: 'Запустить' })).toBeEnabled();
});

it('requires a save before publication and hides launch after edits', async () => {
  renderRoutePage(RouteModule);
  await userEvent.type(await screen.findByRole('textbox', { name: 'Правка' }), 'edit');
  const publish = screen.getByRole('button', { name: 'Опубликовать' });
  expect(publish).toBeDisabled();
  expect(publish).toHaveAttribute('title', 'Есть несохранённые изменения');
  expect(screen.queryByRole('button', { name: 'Запустить' })).not.toBeInTheDocument();
  expect(publishTemplate).not.toHaveBeenCalled();
});

it.each([
  { revision: 1, published: false, newDraft: 'true' },
  { revision: 1, published: true, newDraft: 'false' },
  { revision: 2, published: false, newDraft: 'false' },
])(
  'passes newDraft=$newDraft for revision $revision',
  async ({ revision, published, newDraft }) => {
    getTemplate.mockResolvedValue({ ...current(), revision, published });
    renderRoutePage(RouteModule);
    expect(await screen.findByTestId('workspace')).toHaveAttribute('data-new-draft', newDraft);
  },
);

it('preserves edits and the original token after a stale save and background refresh', async () => {
  updateTemplate.mockRejectedValue(new ApiError(409, 'Conflict'));
  renderRoutePage(RouteModule);
  await userEvent.type(await screen.findByRole('textbox', { name: 'Правка' }), 'my edits');
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить fixture' }));
  await waitFor(() => {
    expect(updateTemplate).toHaveBeenCalledTimes(1);
  });
  getTemplate.mockResolvedValue({ ...current(), revision: 9, published: true });
  await userEvent.click(screen.getByRole('button', { name: 'Обновить fixture' }));
  await waitFor(() => {
    expect(getTemplate).toHaveBeenCalledTimes(2);
  });
  expect(screen.getByRole('textbox', { name: 'Правка' })).toHaveValue('my edits');
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить fixture' }));
  await waitFor(() => {
    expect(updateTemplate).toHaveBeenLastCalledWith('demo', current().body, 7);
  });
  expect(screen.getByRole('button', { name: 'Опубликовать' })).toBeDisabled();
  expect(screen.getByRole('alert')).toHaveTextContent('Ваши правки остались в редакторе');
  await userEvent.click(screen.getByRole('button', { name: 'Загрузить сохранённое' }));
  await waitFor(() => {
    expect(screen.getByRole('textbox', { name: 'Правка' })).toHaveValue('');
  });
  expect(screen.queryByRole('alert')).not.toBeInTheDocument();
});

it('keeps the editor available without claiming a revision change for an ambiguous publication refusal', async () => {
  publishTemplate.mockRejectedValue(new ApiError(409, 'Conflict'));
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByRole('button', { name: 'Опубликовать' }));
  await waitFor(() => {
    expect(publishTemplate).toHaveBeenCalledWith('demo', 7);
  });
  expect(screen.getByTestId('workspace')).toHaveAttribute('data-readonly', 'false');
  expect(screen.queryByRole('button', { name: 'Запустить' })).not.toBeInTheDocument();
  expect(screen.getByRole('alert')).toHaveTextContent('ревизия или исполняемые зависимости');
  expect(screen.getByRole('alert')).not.toHaveTextContent('Процесс изменён в другой вкладке');
});

it('keeps secondary sections collapsed without unmounting schedule controls', async () => {
  getTemplate.mockResolvedValue({ ...current(), published: true });
  renderRoutePage(RouteModule);
  await screen.findByTestId('workspace');
  const summary = screen.getByText('Расписания', { selector: 'summary' });
  const details = summary.closest('details');
  expect(details).not.toHaveAttribute('open');
  const period = screen.getByRole('combobox', { name: 'Период', hidden: true });
  await userEvent.click(summary);
  await userEvent.click(summary);
  expect(screen.getByRole('combobox', { name: 'Период', hidden: true })).toBe(period);
  expect(document.querySelectorAll('details')).toHaveLength(3);
});

it('filters the complete schedule list locally by state', async () => {
  listSchedules.mockResolvedValue([
    { id: 'enabled', every_seconds: 3600, enabled: true, last_run: null },
    { id: 'disabled', every_seconds: 86400, enabled: false, last_run: null },
  ]);
  renderRoutePage(RouteModule);
  await userEvent.click(await screen.findByText('Расписания', { selector: 'summary' }));
  await userEvent.click(await screen.findByRole('button', { name: 'Фильтр: Состояние' }));
  await userEvent.click(screen.getByRole('checkbox', { name: 'включено' }));
  await userEvent.click(screen.getByRole('button', { name: 'Применить' }));
  expect(screen.getAllByText('включено').some((element) => element.closest('td'))).toBe(true);
  expect(screen.queryByText('выключено')).not.toBeInTheDocument();
});

import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import { api, ApiError, type ProcessBody, type Template } from '@/api';
import { demoProcessBody } from '@/test/process-fixtures';
import { renderRoutePage } from '@/test/render-route';
import { stubMatchMedia } from '@/test/match-media';
import * as RouteModule from './processes.$name';

const blocker = vi.hoisted(() =>
  vi.fn<(options: { shouldBlockFn: () => boolean; disabled: boolean }) => { status: 'idle' }>(
    () => ({ status: 'idle' }),
  ),
);
vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/processes/demo', params: { name: 'demo' } }),
  useBlocker: blocker,
}));
vi.mock('@/components/urm/app-shell', () => appShellMock);
vi.mock('@/api', (original) =>
  createApiMock(original, {
    getTemplate: vi.fn(),
    updateTemplate: vi.fn(),
    listActions: vi.fn(),
    listSecrets: vi.fn(),
    listSchedules: vi.fn(),
    listRuns: vi.fn(),
  }),
);

const body: ProcessBody = {
  ...demoProcessBody(),
  nodes: [
    { id: 'done', type: 'set', values: {} },
    { id: 'other', type: 'set', values: {} },
  ],
};
const initial: Template = {
  name: 'demo',
  revision: 7,
  published: false,
  body,
  execution_manifest: null,
  updated_at: '2026-10-21T10:00:00Z',
};
beforeEach(() => {
  vi.clearAllMocks();
  stubMatchMedia(false);
  localStorage.setItem('urm.language', 'ru');
  vi.mocked(api.getTemplate).mockResolvedValue(initial);
  vi.mocked(api.listActions).mockResolvedValue([]);
  vi.mocked(api.listSecrets).mockResolvedValue([]);
  vi.mocked(api.listSchedules).mockResolvedValue([]);
  vi.mocked(api.listRuns).mockResolvedValue({ items: [], total: 0 });
});

it.each(['saved', 'conflict'] as const)(
  'locks graph editing during a deferred PUT and resumes editing after %s',
  async (outcome) => {
    let submitted: ProcessBody | undefined;
    let finish: ((value: Template) => void) | undefined;
    let reject: ((error: Error) => void) | undefined;
    vi.mocked(api.updateTemplate).mockImplementationOnce((_name, graph) => {
      submitted = graph;
      return new Promise((resolve, fail) => {
        finish = resolve;
        reject = fail;
      });
    });
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByTestId('canvas-node-done'));
    const name = await screen.findByRole('textbox', { name: 'Название' });
    fireEvent.change(name, { target: { value: 'A' } });
    fireEvent.blur(name);
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    await waitFor(() => {
      expect(api.updateTemplate).toHaveBeenCalledTimes(1);
    });
    expect(submitted?.nodes.find((node) => node.id === 'done')?.name).toBe('A');
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Название' })).toBeDisabled();
    });
    await userEvent.type(screen.getByRole('textbox', { name: 'Название' }), 'B');
    expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('A');
    expect(screen.queryByRole('button', { name: 'Добавить блок' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Отменить' })).not.toBeInTheDocument();
    expect(blocker.mock.lastCall?.[0].disabled).toBe(false);
    expect(blocker.mock.lastCall?.[0].shouldBlockFn()).toBe(true);
    const canvas = screen.getByTestId('canvas');
    const position = screen.getByTestId('canvas-node-done').getAttribute('style');
    for (const event of [
      { key: 'Delete' },
      { key: 'z', ctrlKey: true },
      { key: 'ArrowRight', shiftKey: true },
    ])
      fireEvent.keyDown(canvas, event);
    expect(screen.getByTestId('canvas-node-done')).toHaveAttribute('style', position);
    await userEvent.click(screen.getByTestId('canvas-node-other'));
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('other');
    await userEvent.click(screen.getByTestId('canvas-node-done'));
    expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('A');
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    expect(api.updateTemplate).toHaveBeenCalledTimes(1);
    if (!submitted || !finish || !reject) throw new Error('PUT fixture did not start');
    const saved = { ...initial, body: submitted, revision: 8 };
    if (outcome === 'saved') {
      vi.mocked(api.getTemplate).mockResolvedValue(saved);
      await act(async () => {
        finish?.(saved);
        await Promise.resolve();
      });
    } else {
      await act(async () => {
        reject?.(new ApiError(409, 'Stale revision'));
        await Promise.resolve();
      });
      expect(await screen.findByRole('alert')).toHaveTextContent(
        'Ваши правки остались в редакторе',
      );
      expect(screen.getByText('Есть несохранённые изменения')).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Опубликовать' })).toBeDisabled();
    }
    await userEvent.click(await screen.findByTestId('canvas-node-done'));
    const resumed = screen.getByRole('textbox', { name: 'Название' });
    expect(resumed).toBeEnabled();
    expect(resumed).toHaveValue('A');
    expect(screen.getByTestId('canvas-node-other')).toBeInTheDocument();
    if (outcome === 'conflict') {
      await userEvent.click(screen.getByRole('button', { name: 'Отменить' }));
      expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('');
      await userEvent.click(screen.getByRole('button', { name: 'Вернуть' }));
      expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('A');
    }
    fireEvent.change(resumed, { target: { value: 'C' } });
    fireEvent.blur(resumed);
    await userEvent.click(screen.getByRole('button', { name: 'Отменить' }));
    expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('A');
    await userEvent.click(screen.getByRole('button', { name: 'Вернуть' }));
    expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('C');
  },
);

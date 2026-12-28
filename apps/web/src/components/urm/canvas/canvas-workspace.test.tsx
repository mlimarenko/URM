import { createMatchMedia, stubMatchMedia } from '@/test/match-media';
import { renderWithProviders } from '@/test/render';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { type Mock, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api, type ProcessBody } from '@/api';
import { ProcessWorkspace, type ProcessWorkspaceProps } from './canvas-workspace';
import { useState } from 'react';

vi.mock('@tanstack/react-router', () => ({
  useBlocker: () => ({
    status: 'idle',
    current: undefined,
    next: undefined,
    action: undefined,
    proceed: undefined,
    reset: undefined,
  }),
}));

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).createApiMock(importOriginal, {
    listActions: vi.fn(),
    listSecrets: vi.fn(),
    renameGraphNode: vi.fn(),
  }),
);

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action', action: 'directory.create_user', ui: { x: 16, y: 16 } },
    { id: 'done', type: 'set', values: {}, ui: { x: 312, y: 16 } },
  ],
  edges: [],
};

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  vi.mocked(api.listActions).mockResolvedValue([]);
  vi.mocked(api.listSecrets).mockResolvedValue([]);
  vi.mocked(api.renameGraphNode).mockResolvedValue({
    ...body,
    start: 'renamed',
    nodes: [
      { id: 'renamed', type: 'action', action: 'directory.create_user', ui: { x: 16, y: 16 } },
      { id: 'done', type: 'set', values: {}, ui: { x: 312, y: 16 } },
    ],
  });
});

afterEach(() => {
  vi.restoreAllMocks();
});

function renderWorkspace(props: Partial<ProcessWorkspaceProps> & { body: ProcessBody }) {
  return renderWithProviders(<ProcessWorkspace {...props} />);
}

function arrangeNumericInspector(narrow: boolean) {
  let resize: ((event: MediaQueryListEvent) => void) | undefined;
  vi.stubGlobal('matchMedia', (query: string) => {
    const result = createMatchMedia(narrow)(query);
    if (query === '(max-width: 1023px)')
      result.addEventListener = (
        _type: string,
        listener:
          EventListenerOrEventListenerObject | ((event: MediaQueryListEvent) => void) | null,
      ) => {
        resize = listener as (event: MediaQueryListEvent) => void;
      };
    return result;
  });
  vi.mocked(api.listActions).mockResolvedValue([
    {
      ...mockPluginIdentity,
      name: 'consume',
      package: 'test',
      form_check: false,
      provider_kinds: [],
      inputs_schema: {
        type: 'object',
        properties: { count: { type: 'integer', title: 'Count' } },
      },
    },
  ]);
  const onSave = vi.fn();
  renderWorkspace({
    body: {
      ...body,
      nodes: [
        { id: 'a', type: 'action', action: 'consume', inputs: { count: 7 } },
        { id: 'done', type: 'set', values: {} },
      ],
    },
    onSave,
  });
  return { onSave, resize: (event: MediaQueryListEvent) => resize?.(event) };
}

/** Select node `a` and type `value` into its identifier field. */
async function typeNodeId(value: string): Promise<void> {
  await userEvent.click(screen.getByTestId('canvas-node-a'));
  const input = await screen.findByRole('textbox', { name: 'Идентификатор' });
  await userEvent.clear(input);
  await userEvent.type(input, value);
}

/** Press Ctrl+S and return the body handed to `onSave`. */
async function saveAndReadBody(onSave: Mock): Promise<ProcessBody> {
  fireEvent.keyDown(window, { key: 's', ctrlKey: true });
  await waitFor(() => {
    expect(onSave).toHaveBeenCalledTimes(1);
  });
  return onSave.mock.calls[0]?.[0] as ProcessBody;
}

async function openAdvancedSettings(): Promise<void> {
  await userEvent.click(screen.getByText('Дополнительные настройки', { selector: 'summary' }));
}

async function restoreCleanDraft(input: HTMLElement, original: string, onDirtyChange: Mock) {
  fireEvent.change(input, { target: { value: original } });
  await waitFor(() => {
    expect(onDirtyChange).toHaveBeenLastCalledWith(false);
  });
}

describe('ProcessWorkspace', () => {
  it.each([false, true])(
    'seeds and preserves palette action inputs (narrow=%s)',
    async (narrow) => {
      stubMatchMedia(narrow);
      vi.mocked(api.listActions).mockResolvedValue([
        {
          ...mockPluginIdentity,
          name: 'onboarding.prepare',
          package: 'mounted.onboarding',
          form_check: false,
          provider_kinds: [],
          inputs_schema: {
            type: 'object',
            required: ['login'],
            properties: {
              login: { type: 'string', title: 'Login' },
              department: { type: 'string', title: 'Department', default: 'IT' },
            },
          },
          outputs_schema: { type: 'object', properties: { handle: { type: 'string' } } },
        },
      ]);
      const onSave = vi.fn();
      const workspace = renderWorkspace({
        body: {
          schema_version: 1,
          start: 'a',
          launch_form: {
            kind: 'inline',
            schema: { type: 'object', properties: { login: { type: 'string' } } },
          },
          nodes: [{ id: 'a', type: 'set', values: {} }],
          edges: [],
        },
        onSave,
      });
      await userEvent.click(screen.getByRole('button', { name: 'Добавить блок' }));
      await userEvent.click(await screen.findByText('onboarding'));
      await userEvent.click(screen.getByRole('button', { name: 'onboarding.prepare' }));
      expect(await screen.findByRole('textbox', { name: 'Department' })).toHaveValue('IT');
      await userEvent.click(screen.getAllByRole('button', { name: 'Ссылка / выражение' })[0]!);
      await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
      await userEvent.click(screen.getByRole('button', { name: 'form.login' }));
      const department = screen.getByRole('textbox', { name: 'Department' });
      await userEvent.clear(department);
      await userEvent.type(department, 'HR');
      const saved = await saveAndReadBody(onSave);
      expect(saved.nodes.find((node) => node.action === 'onboarding.prepare')?.inputs).toEqual({
        login: '{{ form.login }}',
        department: 'HR',
      });
      workspace.unmount();
      renderWorkspace({ body: saved, onSave: vi.fn() });
      await userEvent.click(screen.getByTestId('canvas-node-action_1'));
      expect(await screen.findByRole('textbox', { name: 'Login' })).toHaveValue('{{ form.login }}');
      expect(screen.getByRole('textbox', { name: 'Department' })).toHaveValue('HR');
    },
  );
  it('guides a fresh draft from its starter block to the block palette', async () => {
    stubMatchMedia(false);
    const starter: ProcessBody = {
      schema_version: 1,
      launch_form: {
        kind: 'inline',
        schema: {
          type: 'object',
          title: 'Форма запуска',
          properties: {},
          required: [],
          additionalProperties: false,
        },
      },
      start: 'start',
      nodes: [{ id: 'start', name: 'Начальные значения', type: 'set', values: { note: 'начало' } }],
      edges: [],
    };
    const onSave = vi.fn();
    const { container } = renderWorkspace({ body: starter, newDraft: true, onSave });

    expect(screen.getByText(/Создаётся черновик с одним блоком/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Сохранить' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Блоки процесса' }));
    expect(screen.getByRole('heading', { name: 'Блоки процесса' })).toBeInTheDocument();
    const condition = container.querySelector<HTMLElement>('[data-urm-block-kind="condition"]');
    if (!condition) throw new Error('Missing condition palette block');
    fireEvent.click(condition);

    expect(screen.queryByText(/Создаётся черновик с одним блоком/)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Сохранить' })).toBeEnabled();
  });

  it('does not show the creation guide outside a fresh draft', () => {
    stubMatchMedia(false);
    renderWorkspace({
      body: {
        schema_version: 1,
        start: 'start',
        nodes: [{ id: 'start', type: 'set', values: { note: 'start' } }],
        edges: [],
      },
      newDraft: false,
    });
    expect(screen.queryByText(/Создаётся черновик с одним блоком/)).not.toBeInTheDocument();
  });

  it('shows local validation on the block and in the summary after Validate', async () => {
    stubMatchMedia(false);
    renderWorkspace({
      body: {
        schema_version: 1,
        start: 'a',
        nodes: [{ id: 'a', type: 'action' }],
        edges: [],
      },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Проверить' }));
    const region = await screen.findByRole('region', { name: 'Диагностика (1)' });
    expect(region).toHaveTextContent('Действие недоступно. Выберите действие из каталога.');
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('a');
  });

  it('shows clickable localized node, edge and graph diagnostics without raw messages', async () => {
    stubMatchMedia(false);
    renderWorkspace({
      body: {
        ...body,
        edges: [{ from: 'a', to: 'done' }],
      },
      violations: [
        {
          node_id: 'a',
          code: 'required_input',
          path: '/nodes/0/inputs/login',
          message: 'raw backend node secret',
        },
        {
          node_id: null,
          code: 'expression_syntax',
          path: '/edges/0/when',
          message: 'raw backend edge secret',
        },
        {
          node_id: null,
          code: 'unknown_top_level_key',
          path: '/secret',
          message: 'raw backend graph secret',
        },
      ],
    });
    const region = await screen.findByRole('region', { name: 'Диагностика (3)' });
    expect(region).not.toHaveTextContent('raw backend');
    expect(region).toHaveTextContent('Заполните обязательный параметр.');
    expect(region).toHaveTextContent('Проверьте выражение: оно пустое или содержит ошибку.');
    expect(region).toHaveTextContent('Неизвестный параметр.');
    await userEvent.click(
      within(region).getByRole('button', { name: /Заполните обязательный параметр/ }),
    );
    expect(await screen.findByRole('textbox', { name: 'Идентификатор' })).toHaveValue('a');
  });

  it('keeps process exports and notifications folded under additional settings', async () => {
    stubMatchMedia(false);
    renderWorkspace({ body, onSave: vi.fn() });
    const summary = screen.getByText('Дополнительные настройки', { selector: 'summary' });
    const details = summary.closest('details');
    expect(details).not.toHaveAttribute('open');
    await openAdvancedSettings();
    expect(details).toHaveAttribute('open');
    expect(screen.getByRole('button', { name: 'Выходы процесса' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Уведомления: 0' })).toBeInTheDocument();
  });

  it('adds a subflow from the palette and opens its child inspector', async () => {
    stubMatchMedia(false);
    const { container } = renderWorkspace({ body, onSave: vi.fn() });
    await userEvent.click(screen.getByRole('button', { name: 'Добавить блок' }));
    const block = container.querySelector<HTMLElement>('[data-urm-block-kind="subflow"]');
    if (!block) throw new Error('Missing subflow palette block');
    fireEvent.click(block);
    expect(await screen.findByRole('combobox', { name: 'Дочерний процесс' })).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('subflow_1');
  });
  it('does not treat a pending export draft as a numeric selection lock', async () => {
    stubMatchMedia(false);
    renderWorkspace({ body, onSave: vi.fn() });
    await openAdvancedSettings();
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Название' }), {
      target: { value: 'Draft' },
    });
    fireEvent.click(screen.getByTestId('canvas-node-a'));
    await userEvent.click(screen.getByRole('button', { name: 'Отмена' }));
    expect(await screen.findByRole('textbox', { name: 'Идентификатор' })).toHaveValue('a');
  });
  it('keeps the narrow inspector open on dismissal until the invalid number is cleared', async () => {
    const { onSave, resize } = arrangeNumericInspector(true);
    await userEvent.click(screen.getByRole('button', { name: 'Выбрать блок «Действие» · a' }));
    const count = await screen.findByRole('spinbutton', { name: 'Count' });
    fireEvent.change(count, { target: { value: '2.5' } });
    await userEvent.keyboard('{Escape}');
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toHaveValue(2.5);
    act(() => {
      resize({ matches: false } as MediaQueryListEvent);
    });
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toBe(count);
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    await act(async () => {
      await Promise.resolve();
    });
    expect(onSave).not.toHaveBeenCalled();
    fireEvent.change(count, { target: { value: '' } });
    await userEvent.click(screen.getByRole('button', { name: 'Закрыть свойства' }));
    expect(screen.queryByRole('spinbutton', { name: 'Count' })).not.toBeInTheDocument();
    expect((await saveAndReadBody(onSave)).nodes[0]?.inputs?.count).toBeUndefined();
  });
  it('keeps an invalid numeric buffer through selection attempts and viewport changes until corrected', async () => {
    const { onSave, resize } = arrangeNumericInspector(false);
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    const count = await screen.findByRole('spinbutton', { name: 'Count' });
    fireEvent.change(count, { target: { value: '2.5' } });
    await userEvent.click(screen.getByTestId('canvas-node-done'));
    await userEvent.click(screen.getByRole('button', { name: 'Закрыть свойства' }));
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toHaveValue(2.5);
    act(() => {
      resize({ matches: true } as MediaQueryListEvent);
    });
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toBe(count);
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    await act(async () => {
      await Promise.resolve();
    });
    expect(onSave).not.toHaveBeenCalled();
    fireEvent.change(count, { target: { value: '8' } });
    expect((await saveAndReadBody(onSave)).nodes[0]?.inputs?.count).toBe(8);
  });
  it('saves exports through document history and blocks an invalid visible schema draft', async () => {
    stubMatchMedia(false);
    const onSave = vi.fn();
    const withExports: ProcessBody = {
      ...body,
      outputs_schema: {
        type: 'object',
        title: 'Outputs',
        additionalProperties: false,
        properties: { count: { type: 'integer', title: 'Count' } },
        required: ['count'],
      },
      outputs: { count: 1 },
    };
    renderWorkspace({ body: withExports, onSave });
    await openAdvancedSettings();
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Название' }), { target: { value: '' } });
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    await act(async () => {
      await Promise.resolve();
    });
    expect(onSave).not.toHaveBeenCalled();
    fireEvent.change(screen.getByRole('textbox', { name: 'Название' }), {
      target: { value: 'Outputs' },
    });
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Count' }), {
      target: { value: '42' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    await userEvent.click(screen.getByRole('button', { name: 'Отменить' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вернуть' }));
    const saved = await saveAndReadBody(onSave);
    expect(saved.outputs).toEqual({ count: 42 });
    expect(saved.outputs_schema?.title).toBe('Outputs');
  });
  it('keeps the narrow inspector and accessible busy feedback open until rename settles', async () => {
    stubMatchMedia(true);
    let finish: ((body: ProcessBody) => void) | undefined;
    vi.mocked(api.renameGraphNode).mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    renderWorkspace({ body, onSave: vi.fn() });
    await userEvent.click(screen.getByRole('button', { name: 'Выбрать блок «Действие» · a' }));
    const identifier = await screen.findByRole('textbox', { name: 'Идентификатор' });
    fireEvent.change(identifier, { target: { value: 'renamed' } });
    fireEvent.keyDown(identifier, { key: 'Enter' });
    await waitFor(() => {
      expect(api.renameGraphNode).toHaveBeenCalledTimes(1);
    });
    expect(identifier).toBeDisabled();
    expect(
      screen.getByText('Переименование блока… Изменения и история временно недоступны.'),
    ).toHaveRole('status');
    await userEvent.keyboard('{Escape}');
    expect(screen.getByRole('dialog', { name: 'Параметры узла' })).toBeVisible();
    expect(identifier).toHaveValue('renamed');
    await act(async () => {
      finish?.({
        ...body,
        start: 'renamed',
        nodes: [
          { id: 'renamed', type: 'action', action: 'directory.create_user' },
          { id: 'done', type: 'set', values: {} },
        ],
      });
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toBeEnabled();
    });
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveFocus();
  });
  it('vetoes a rename before an invalid local guard draft could be lost on remount', async () => {
    const graph: ProcessBody = {
      schema_version: 1,
      launch_form: {
        kind: 'inline',
        schema: { type: 'object', properties: { count: { type: 'integer' } }, required: ['count'] },
      },
      start: 'a',
      nodes: [
        { id: 'a', type: 'condition' },
        { id: 'done', type: 'set', values: {} },
      ],
      edges: [{ from: 'a', to: 'done', when: 'form.count >= 3' }],
    };
    renderWorkspace({ body: graph, onSave: vi.fn() });
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    const literal = await screen.findByRole('textbox', { name: 'Условие перехода 1: Значение' });
    fireEvent.change(literal, { target: { value: '-' } });
    const identifier = screen.getByRole('textbox', { name: 'Идентификатор' });
    fireEvent.change(identifier, { target: { value: 'renamed' } });
    fireEvent.keyDown(identifier, { key: 'Enter' });
    await act(async () => {
      await Promise.resolve();
    });
    expect(api.renameGraphNode).not.toHaveBeenCalled();
    expect(literal).toHaveValue('-');
    expect(identifier).toHaveValue('renamed');
    expect(screen.getByTestId('canvas-node-a')).toBeVisible();
  });
  it('coalesces rename and saves, preserves the pending name, locks authoring and applies one undoable response', async () => {
    let finish: ((body: ProcessBody) => void) | undefined;
    vi.mocked(api.renameGraphNode).mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    const nameControl = await screen.findByRole('textbox', { name: 'Название' });
    fireEvent.change(nameControl, { target: { value: 'First edit' } });
    fireEvent.blur(nameControl);
    fireEvent.change(nameControl, { target: { value: 'Pending name' } });
    const identifier = screen.getByRole('textbox', { name: 'Идентификатор' });
    fireEvent.change(identifier, { target: { value: 'renamed' } });
    fireEvent.keyDown(identifier, { key: 'Enter' });
    await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    fireEvent.blur(identifier);
    await waitFor(() => {
      expect(api.renameGraphNode).toHaveBeenCalledTimes(1);
    });
    expect(vi.mocked(api.renameGraphNode).mock.calls[0]?.[0].nodes[0]?.name).toBe('Pending name');
    expect(identifier).toBeDisabled();
    expect(
      screen.getByText('Переименование блока… Изменения и история временно недоступны.'),
    ).toHaveRole('status');
    fireEvent.click(screen.getByTestId('canvas-node-done'));
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true });
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toBe(identifier);
    expect(nameControl).toHaveValue('Pending name');
    expect(onSave).not.toHaveBeenCalled();
    const response: ProcessBody = {
      ...body,
      start: 'renamed',
      nodes: [
        { id: 'renamed', type: 'action', action: 'directory.create_user', name: 'Pending name' },
        { id: 'done', type: 'set', values: {} },
      ],
    };
    await act(async () => {
      finish?.(response);
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(onSave).toHaveBeenCalledTimes(1);
    });
    expect(onSave.mock.calls[0]?.[0]).toMatchObject(response);
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('renamed');
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveFocus();
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true });
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('a');
    expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('First edit');
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true, shiftKey: true });
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('renamed');
    expect(screen.getByRole('textbox', { name: 'Название' })).toHaveValue('Pending name');
  });

  it('keeps a failed rename draft visible and does not change or save the graph', async () => {
    vi.mocked(api.renameGraphNode).mockRejectedValue(
      new Error('backend expression text must not leak'),
    );
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });
    await typeNodeId('renamed');
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    await screen.findAllByRole('alert');
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toHaveValue('renamed');
    expect(screen.getByTestId('canvas-node-a')).toBeVisible();
    expect(screen.queryByText('backend expression text must not leak')).toBeNull();
    expect(onSave).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Отменить' })).toBeDisabled();
  });

  it('uses the current save callback when it changes while a rename guard is pending', async () => {
    let finish: ((body: ProcessBody) => void) | undefined;
    vi.mocked(api.renameGraphNode).mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const firstSave = vi.fn();
    const nextSave = vi.fn();
    function Harness() {
      const [swapped, setSwapped] = useState(false);
      return (
        <>
          <button
            onClick={() => {
              setSwapped(true);
            }}
          >
            Swap callback
          </button>
          <ProcessWorkspace body={body} onSave={swapped ? nextSave : firstSave} />
        </>
      );
    }
    renderWithProviders(<Harness />);
    await typeNodeId('renamed');
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    await waitFor(() => {
      expect(api.renameGraphNode).toHaveBeenCalledTimes(1);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Swap callback' }));
    const response: ProcessBody = {
      ...body,
      start: 'renamed',
      nodes: [
        { id: 'renamed', type: 'action', action: 'directory.create_user' },
        { id: 'done', type: 'set', values: {} },
      ],
    };
    await act(async () => {
      finish?.(response);
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(nextSave).toHaveBeenCalledTimes(1);
    });
    expect(firstSave).not.toHaveBeenCalled();
  });

  it.each(['reset', 'readonly', 'unmount'] as const)(
    'aborts and ignores a late rename response after %s',
    async (transition) => {
      let finish: ((body: ProcessBody) => void) | undefined;
      vi.mocked(api.renameGraphNode).mockReturnValue(
        new Promise((resolve) => {
          finish = resolve;
        }),
      );
      const onSave = vi.fn();
      function Harness() {
        const [changed, setChanged] = useState(false);
        const fresh: ProcessBody = {
          schema_version: 1,
          start: 'fresh',
          nodes: [{ id: 'fresh', type: 'set' }],
          edges: [],
        };
        return (
          <>
            <button
              onClick={() => {
                setChanged(true);
              }}
            >
              Transition
            </button>
            <ProcessWorkspace
              body={changed && transition === 'reset' ? fresh : body}
              readOnly={changed && transition === 'readonly'}
              onSave={onSave}
            />
          </>
        );
      }
      const view = renderWithProviders(<Harness />);
      await typeNodeId('renamed');
      fireEvent.keyDown(window, { key: 's', ctrlKey: true });
      await waitFor(() => {
        expect(api.renameGraphNode).toHaveBeenCalledTimes(1);
      });
      const signal = vi.mocked(api.renameGraphNode).mock.calls[0]?.[3];
      if (transition === 'unmount') view.unmount();
      else await userEvent.click(screen.getByRole('button', { name: 'Transition' }));
      expect(signal?.aborted).toBe(true);
      await act(async () => {
        finish?.({ ...body, start: 'renamed', nodes: [{ id: 'renamed', type: 'set' }], edges: [] });
        await Promise.resolve();
      });
      expect(onSave).not.toHaveBeenCalled();
      expect(screen.queryByTestId('canvas-node-renamed')).toBeNull();
    },
  );
  it('keeps the selected action literal display synchronized with real Undo and Redo', async () => {
    stubMatchMedia(false);
    vi.mocked(api.listActions).mockResolvedValue([
      {
        ...mockPluginIdentity,
        name: 'consume',
        package: 'test',
        form_check: false,
        provider_kinds: [],
        inputs_schema: { type: 'object', properties: { field: { type: 'number' } } },
      },
    ]);
    const onSave = vi.fn();
    renderWorkspace({
      body: {
        schema_version: 1,
        launch_form: {
          kind: 'inline',
          schema: {
            type: 'object',
            properties: { count: { type: 'number' } },
            required: ['count'],
          },
        },
        start: 'a',
        nodes: [{ id: 'a', type: 'action', action: 'consume', inputs: { field: 12.5 } }],
        edges: [],
      },
      onSave,
    });
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    await screen.findByRole('spinbutton', { name: 'field' });
    const identifier = screen.getByRole('textbox', { name: 'Идентификатор' });
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    await userEvent.click(screen.getByRole('button', { name: 'form.count' }));
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true });
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true });
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toBe(identifier);
    expect(screen.getByRole('spinbutton', { name: 'field' })).toHaveValue(12.5);
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true, shiftKey: true });
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true, shiftKey: true });
    expect(screen.getByRole('textbox', { name: 'field' })).toHaveValue('{{ form.count }}');
    fireEvent.keyDown(screen.getByTestId('canvas'), { key: 'z', ctrlKey: true });
    expect((await saveAndReadBody(onSave)).nodes[0]?.inputs?.field).toBe(12.5);
  });
  it.each([false, true])(
    'propagates canonical catalog/custom labels through published cards, list, search and inspector (narrow=%s)',
    async (narrow) => {
      stubMatchMedia(narrow);
      const labels = [
        'Создать учётную запись',
        'Добавить в группы',
        'Создать почту',
        'Отправить уведомление',
      ];
      const ids = [
        'directory.create_user',
        'directory.add_to_groups',
        'mail.create_mailbox',
        'notify.send_message',
      ];
      vi.mocked(api.listActions).mockResolvedValue(
        ids.map((name, index) => ({
          ...mockPluginIdentity,
          name,
          description: labels[index] ?? null,
          package: 'test',
          form_check: false,
          provider_kinds: [],
        })),
      );
      const published: ProcessBody = {
        schema_version: 1,
        start: 'step0',
        nodes: ids.map((action, index) => ({
          id: `step${String(index)}`,
          type: 'action',
          action,
          ...(index === 3 ? { name: 'Личное уведомление' } : {}),
        })),
        edges: [
          { from: 'step0', to: 'step1' },
          { from: 'step1', to: 'step2' },
          { from: 'step2', to: 'step3' },
        ],
      };
      renderWorkspace({ body: published, readOnly: true });
      await waitFor(() => {
        expect(screen.getByTestId('canvas-node-step0')).toHaveTextContent(labels[0] ?? '');
      });
      for (const [index, label] of [...labels.slice(0, 3), 'Личное уведомление'].entries()) {
        const card = screen.getByTestId(`canvas-node-step${String(index)}`);
        expect(card).toHaveAccessibleName(new RegExp(label));
        expect(card).toHaveTextContent(label);
        expect(card).not.toHaveTextContent(ids[index] ?? 'not-an-action');
        if (narrow)
          expect(
            screen.getByRole('button', { name: `Выбрать блок «${label}» · step${String(index)}` }),
          ).toHaveTextContent(label);
      }
      const canvas = screen.getByTestId('canvas');
      canvas.focus();
      fireEvent.keyDown(canvas, { key: 'f', ctrlKey: true });
      const search = await screen.findByRole('textbox', { name: 'Поиск по блокам' });
      fireEvent.change(search, { target: { value: 'Личное' } });
      expect(screen.getByTestId('graph-search-result-step3')).toHaveTextContent(
        'Личное уведомление',
      );
      fireEvent.change(search, { target: { value: 'Создать почту' } });
      expect(screen.getByTestId('graph-search-result-step2')).toHaveTextContent('Создать почту');
      fireEvent.keyDown(search, { key: 'Escape' });
      await userEvent.click(screen.getByTestId('canvas-node-step2'));
      expect(await screen.findByRole('textbox', { name: 'Название' })).toHaveAttribute(
        'placeholder',
        'Создать почту',
      );
      expect(screen.getByRole('textbox', { name: 'Название' })).toBeDisabled();
    },
  );
  it('blocks parent publication for invalid local numeric drafts and clears on resolve, inspector dismissal and body reset', async () => {
    const persisted: ProcessBody = {
      schema_version: 1,
      start: 'a',
      launch_form: {
        kind: 'inline',
        schema: {
          type: 'object',
          properties: { count: { type: 'integer' } },
          'x-urm-order': ['count'],
          required: ['count'],
          additionalProperties: false,
        },
      },
      nodes: [
        { id: 'a', type: 'condition' },
        { id: 'b', type: 'set', values: {} },
      ],
      edges: [
        { from: 'a', to: 'b', when: 'form.count >= 3' },
        { from: 'a', to: null },
      ],
    };
    const onSave = vi.fn();
    function ParentHarness() {
      const [dirty, setDirty] = useState(false);
      const [current, setCurrent] = useState(persisted);
      return (
        <>
          <ProcessWorkspace
            body={current}
            onSave={onSave}
            onDirtyChange={(next) => {
              setDirty(next);
            }}
          />
          <button disabled={dirty}>Parent publish</button>
          <button
            onClick={() => {
              setCurrent({
                ...persisted,
                nodes: persisted.nodes.map((node) => ({ ...node, name: 'Reloaded' })),
              });
            }}
          >
            Reset body
          </button>
        </>
      );
    }
    renderWithProviders(<ParentHarness />);
    const publish = screen.getByRole('button', { name: 'Parent publish' });
    expect(publish).toBeEnabled();
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    const input = await screen.findByRole('textbox', { name: 'Условие перехода 1: Значение' });
    fireEvent.change(input, { target: { value: '-' } });
    await waitFor(() => {
      expect(publish).toBeDisabled();
    });
    fireEvent.blur(input);
    expect(publish).toBeDisabled();
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    expect(onSave).not.toHaveBeenCalled();
    fireEvent.change(input, { target: { value: '3' } });
    await waitFor(() => {
      expect(publish).toBeEnabled();
    });
    fireEvent.change(input, { target: { value: '9007199254740993' } });
    await waitFor(() => {
      expect(publish).toBeDisabled();
    });
    await userEvent.click(screen.getByRole('button', { name: 'Закрыть свойства' }));
    await waitFor(() => {
      expect(publish).toBeEnabled();
    });
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    fireEvent.change(await screen.findByRole('textbox', { name: 'Условие перехода 1: Значение' }), {
      target: { value: '-' },
    });
    await waitFor(() => {
      expect(publish).toBeDisabled();
    });
    await userEvent.click(screen.getByRole('button', { name: 'Reset body' }));
    await waitFor(() => {
      expect(publish).toBeEnabled();
    });
    expect(
      screen.queryByRole('textbox', { name: 'Условие перехода 1: Значение' }),
    ).not.toBeInTheDocument();
  });
  it.each([
    { label: 'Идентификатор', invalid: '1invalid', pending: 'renamed', original: 'a' },
    { label: 'Название', invalid: ' ', pending: 'Pending name', original: '' },
  ])(
    'reports pending and invalid local $label drafts before commit and after vetoed blur',
    async ({ label, invalid, pending, original }) => {
      const onDirtyChange = vi.fn();
      renderWorkspace({ body, onDirtyChange });
      await waitFor(() => {
        expect(onDirtyChange).toHaveBeenLastCalledWith(false);
      });
      await userEvent.click(screen.getByTestId('canvas-node-a'));
      const input = await screen.findByRole('textbox', { name: label });
      fireEvent.change(input, { target: { value: pending } });
      await waitFor(() => {
        expect(onDirtyChange).toHaveBeenLastCalledWith(true);
      });
      await restoreCleanDraft(input, original, onDirtyChange);
      fireEvent.change(input, { target: { value: invalid } });
      fireEvent.blur(input);
      await waitFor(() => {
        expect(onDirtyChange).toHaveBeenLastCalledWith(true);
      });
      expect(input).toHaveValue(invalid);
      await restoreCleanDraft(input, original, onDirtyChange);
      fireEvent.change(input, { target: { value: invalid } });
      await waitFor(() => {
        expect(onDirtyChange).toHaveBeenLastCalledWith(true);
      });
      await userEvent.click(screen.getByRole('button', { name: 'Закрыть свойства' }));
      await waitFor(() => {
        expect(onDirtyChange).toHaveBeenLastCalledWith(false);
      });
    },
  );
  it('notifies only dirty transitions with the latest inline callback, without a parent render loop', async () => {
    const transitions: { generation: number; dirty: boolean }[] = [];
    function ParentHarness() {
      const [snapshot, setSnapshot] = useState({ dirty: false });
      const [generation, setGeneration] = useState(0);
      const [currentBody, setCurrentBody] = useState(body);
      return (
        <>
          <ProcessWorkspace
            body={currentBody}
            onDirtyChange={(dirty) => {
              if (transitions.length > 10) throw new Error('Dirty callback render loop');
              transitions.push({ generation, dirty });
              setSnapshot({ dirty });
            }}
          />
          <output data-testid="parent-dirty">{String(snapshot.dirty)}</output>
          <button
            onClick={() => {
              setGeneration((value) => value + 1);
            }}
          >
            Refresh callback
          </button>
          <button
            onClick={() => {
              setCurrentBody({
                ...body,
                nodes: body.nodes.map((node) => ({ ...node, name: 'Reloaded' })),
              });
            }}
          >
            Reload body
          </button>
        </>
      );
    }
    renderWithProviders(<ParentHarness />);
    await waitFor(() => {
      expect(transitions).toEqual([{ generation: 0, dirty: false }]);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Refresh callback' }));
    expect(transitions).toHaveLength(1);
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    const name = await screen.findByRole('textbox', { name: 'Название' });
    fireEvent.change(name, { target: { value: 'Edited' } });
    fireEvent.blur(name);
    await waitFor(() => {
      expect(screen.getByTestId('parent-dirty')).toHaveTextContent('true');
    });
    await userEvent.click(screen.getByRole('button', { name: 'Отменить' }));
    await waitFor(() => {
      expect(screen.getByTestId('parent-dirty')).toHaveTextContent('false');
    });
    await userEvent.click(screen.getByRole('button', { name: 'Вернуть' }));
    await userEvent.click(screen.getByRole('button', { name: 'Reload body' }));
    await waitFor(() => {
      expect(transitions).toEqual([
        { generation: 0, dirty: false },
        { generation: 1, dirty: true },
        { generation: 1, dirty: false },
        { generation: 1, dirty: true },
        { generation: 1, dirty: false },
      ]);
    });
  });
  it('allows read-only click inspection of a valid pinned answer form node', async () => {
    renderWorkspace({
      body: {
        schema_version: 1,
        start: 'answer',
        nodes: [
          {
            id: 'answer',
            type: 'form',
            form: {
              kind: 'inline',
              schema: {
                type: 'object',
                title: 'Ответ инициатора',
                properties: {},
                required: [],
                additionalProperties: false,
                'x-urm-order': [],
              },
            },
          },
        ],
        edges: [],
      },
      readOnly: true,
    });
    await userEvent.click(screen.getByTestId('canvas-node-answer'));
    expect(await screen.findByRole('textbox', { name: 'Идентификатор' })).toHaveValue('answer');
    expect(screen.getByRole('textbox', { name: 'Идентификатор' })).toBeDisabled();
    expect(screen.getByText('Ответ инициатора', { exact: true })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Настроить форму' })).toBeDisabled();
    expect(
      screen.queryByText(/Исполнение этого типа шага пока не поддержано/),
    ).not.toBeInTheDocument();
  });
  it('reports real dirty state including undo and a saved/reloaded body', async () => {
    const onDirtyChange = vi.fn();
    function ReloadHarness() {
      const [current, setCurrent] = useState(body);
      return (
        <>
          <ProcessWorkspace body={current} onDirtyChange={onDirtyChange} />
          <button
            onClick={() => {
              setCurrent({
                ...body,
                nodes: [...body.nodes, { id: 'saved', type: 'set', values: {} }],
              });
            }}
          >
            Reload fixture
          </button>
        </>
      );
    }
    const { container } = renderWithProviders(<ReloadHarness />);
    await waitFor(() => {
      expect(onDirtyChange).toHaveBeenLastCalledWith(false);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Добавить блок' }));
    const waitBlock = container.querySelector<HTMLElement>('[data-urm-block-kind="wait"]');
    if (!waitBlock) throw new Error('Missing wait palette block');
    fireEvent.click(waitBlock);
    await waitFor(() => {
      expect(onDirtyChange).toHaveBeenLastCalledWith(true);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Отменить' }));
    await waitFor(() => {
      expect(onDirtyChange).toHaveBeenLastCalledWith(false);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Вернуть' }));
    await waitFor(() => {
      expect(onDirtyChange).toHaveBeenLastCalledWith(true);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Reload fixture' }));
    await waitFor(() => {
      expect(onDirtyChange).toHaveBeenLastCalledWith(false);
    });
    expect(screen.getByTestId('canvas-node-saved')).toBeInTheDocument();
  });
  it('fetches the current published catalog form and uses its fields in the preview', async () => {
    const getForm = vi.spyOn(api, 'getForm').mockResolvedValue({
      id: 'pinned-form',
      name: 'request',
      title: 'Заявка',
      updated_at: '2026-10-03T00:00:00Z',
      revision: 1,
      published: true,
      created_at: '2026-10-03T00:00:00Z',
      schema: {
        type: 'object',
        title: 'Заявка',
        properties: { department: { type: 'string', title: 'Отдел' } },
        'x-urm-order': ['department'],
        required: [],
        additionalProperties: false,
      },
    });
    renderWorkspace({
      body: { ...body, launch_form: { kind: 'catalog', name: 'request' } },
      onSave: vi.fn(),
    });
    await waitFor(() => {
      expect(getForm).toHaveBeenCalledWith('request');
    });
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    expect(await screen.findByRole('textbox', { name: 'Отдел' })).toBeInTheDocument();
  });

  it('saves a form authored within the process as part of the same graph draft', async () => {
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });
    await userEvent.click(screen.getByRole('button', { name: 'Форма запуска' }));
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect(await screen.findByText('Есть несохранённые изменения')).toBeInTheDocument();
    const saved = await saveAndReadBody(onSave);
    expect(saved.launch_form).toMatchObject({
      kind: 'inline',
      schema: { title: 'Форма запуска', properties: {}, 'x-urm-order': [] },
    });
    expect(saved.start).toBe(body.start);
    expect(saved.edges).toEqual(body.edges);
  });

  it('opens the wide layout around the canvas and shows properties only for a selection', async () => {
    renderWorkspace({ body, onSave: vi.fn() });

    expect(screen.getByTestId('canvas')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Блоки процесса' })).not.toBeInTheDocument();
    expect(screen.queryByText('Выберите блок или связь на холсте.')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Добавить блок' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Сохранить' })).toBeVisible();
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    expect(await screen.findByRole('textbox', { name: 'Название' })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Закрыть свойства' }));
    expect(screen.queryByRole('textbox', { name: 'Название' })).not.toBeInTheDocument();
    await waitFor(() => {
      expect(api.listActions).toHaveBeenCalled();
    });
  });

  it('deletes only the selected transition through its inspector and restores it with Undo', async () => {
    const edges = [
      { from: 'a', to: 'done' },
      { from: 'a', to: null },
    ];
    renderWorkspace({ body: { ...body, edges } });
    fireEvent.pointerDown(screen.getByTestId('canvas-edge-hit-1'));
    expect(screen.getByTestId('canvas')).toHaveFocus();
    await userEvent.click(screen.getByRole('button', { name: 'Удалить связь' }));
    expect(screen.queryByTestId('canvas-edge-hit-1')).not.toBeInTheDocument();
    expect(screen.getByTestId('canvas-edge-hit-0')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Отменить' }));
    expect(screen.getByTestId('canvas-edge-hit-1')).toBeInTheDocument();
    expect(screen.queryByText('Есть несохранённые изменения')).not.toBeInTheDocument();
  });

  it('marks the document dirty after an edit and saves the serialized body on Ctrl+S', async () => {
    const onSave = vi.fn();
    const { container } = renderWorkspace({ body, onSave });

    expect(screen.queryByText('Есть несохранённые изменения')).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: 'Добавить блок' }));
    const waitBlock = container.querySelector<HTMLElement>('[data-urm-block-kind="wait"]');
    if (!waitBlock) throw new Error('palette is missing the wait block');
    fireEvent.click(waitBlock);

    expect(await screen.findByText('Есть несохранённые изменения')).toBeInTheDocument();

    const saved = await saveAndReadBody(onSave);
    expect(saved.nodes.some((node) => node.type === 'wait')).toBe(true);
    expect(saved.nodes.find((node) => node.type === 'wait')?.ui).toBeUndefined();
  });

  it('commits a typed block identifier before Ctrl+S saves', async () => {
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });

    await typeNodeId('renamed');

    const saved = await saveAndReadBody(onSave);
    expect(saved.nodes.map((node) => node.id)).toContain('renamed');
    expect(saved.nodes.map((node) => node.id)).not.toContain('a');
  });

  it('commits a typed display name before saving, without rewriting graph identity', async () => {
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    await userEvent.type(await screen.findByRole('textbox', { name: 'Название' }), 'Создать почту');
    const saved = await saveAndReadBody(onSave);
    expect(saved.nodes[0]?.name).toBe('Создать почту');
    expect(saved.nodes[0]?.id).toBe('a');
    expect(saved.start).toBe(body.start);
    expect(saved.edges).toEqual(body.edges);
  });

  it('saves both a pending display name and identifier rename to the same node', async () => {
    vi.mocked(api.renameGraphNode).mockResolvedValue({
      ...body,
      start: 'renamed',
      nodes: [
        { id: 'renamed', type: 'action', action: 'directory.create_user', name: 'Создать почту' },
        { id: 'done', type: 'set', values: {} },
      ],
    });
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    const name = await screen.findByRole('textbox', { name: 'Название' });
    fireEvent.change(name, { target: { value: 'Создать почту' } });
    fireEvent.change(screen.getByRole('textbox', { name: 'Идентификатор' }), {
      target: { value: 'renamed' },
    });
    const saved = await saveAndReadBody(onSave);
    expect(saved.nodes[0]).toMatchObject({ id: 'renamed', name: 'Создать почту' });
  });

  it('refuses to save an invalid typed identifier instead of writing the stale id', async () => {
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });

    await typeNodeId('1bad');

    fireEvent.keyDown(window, { key: 's', ctrlKey: true });

    expect(onSave).not.toHaveBeenCalled();
    expect(
      screen.getByText('Латиница, цифры и «_», первый символ — не цифра.'),
    ).toBeInTheDocument();
  });

  it('removes published editing and palette controls while allowing click inspection', async () => {
    renderWorkspace({ body, readOnly: true });

    expect(screen.getByTestId('canvas')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Каталог блоков' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Добавить блок' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Отменить' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Сохранить' })).not.toBeInTheDocument();
    expect(screen.getByText(/Опубликованная версия/)).toBeInTheDocument();

    // Осмотр: выбираем блок — настройки видны, поля отключены.
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    await waitFor(() => {
      expect(screen.getByText('Параметры узла')).toBeInTheDocument();
    });
    expect(screen.getByLabelText('Идентификатор')).toBeDisabled();
    expect(screen.getByLabelText('Название')).toBeDisabled();
  });

  it.each([
    { narrow: false, readOnly: false, key: '{Enter}' },
    { narrow: false, readOnly: false, key: ' ' },
    { narrow: false, readOnly: true, key: '{Enter}' },
    { narrow: false, readOnly: true, key: ' ' },
    { narrow: true, readOnly: false, key: '{Enter}' },
    { narrow: true, readOnly: false, key: ' ' },
    { narrow: true, readOnly: true, key: '{Enter}' },
    { narrow: true, readOnly: true, key: ' ' },
  ])('opens the keyboard-focused node inspector: %j', async ({ narrow, readOnly, key }) => {
    stubMatchMedia(narrow);
    const onSave = vi.fn();
    renderWorkspace({ body, readOnly, onSave });
    screen.getByTestId('canvas-node-a').focus();
    await userEvent.keyboard('{ArrowDown}');
    expect(screen.getByTestId('canvas-node-done')).toHaveFocus();
    await userEvent.keyboard(key);
    const identifier = await screen.findByRole('textbox', { name: 'Идентификатор' });
    expect(identifier).toHaveValue('done');
    if (readOnly) expect(identifier).toBeDisabled();
    else expect(identifier).toBeEnabled();
    if (narrow && readOnly) expect(screen.getByRole('button', { name: 'Закрыть' })).toHaveFocus();
    expect(screen.queryByText('Есть несохранённые изменения')).not.toBeInTheDocument();
    expect(onSave).not.toHaveBeenCalled();
  });

  it('fetches the catalog for published inspection without rendering a palette', async () => {
    const actions = [
      {
        name: 'directory.add_to_groups',
        package: 'urm-directory-ldap',
        ...mockPluginIdentity,
        form_check: false,
        provider_kinds: ['directory.ldap'],
        inputs_schema: { type: 'object', properties: {} },
        outputs_schema: { type: 'object', properties: {} },
        undo: null,
      },
    ];
    vi.mocked(api.listActions).mockResolvedValue(actions);
    renderWorkspace({ body, readOnly: true });

    await waitFor(() => {
      expect(api.listActions).toHaveBeenCalled();
    });
    expect(screen.queryByRole('textbox', { name: 'Поиск блока' })).not.toBeInTheDocument();
    // Ни один блок не добавился — опубликованное тело неизменно.
    expect(screen.queryByText('Есть несохранённые изменения')).not.toBeInTheDocument();
  });

  it('disables published inspector fields on narrow screens while allowing dismissal', async () => {
    stubMatchMedia(true);
    const onSave = vi.fn();
    renderWorkspace({ body, readOnly: true, onSave });
    await userEvent.click(screen.getByTestId('canvas-node-a'));
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(screen.getByLabelText('Идентификатор')).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Удалить блок' })).toBeDisabled();
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    expect(onSave).not.toHaveBeenCalled();
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    });
  });

  it('exposes canonical undo and redo on the narrow editor', async () => {
    stubMatchMedia(true);
    const onSave = vi.fn();
    renderWorkspace({ body, onSave });
    const undo = screen.getByRole('button', { name: 'Отменить' });
    const redo = screen.getByRole('button', { name: 'Вернуть' });
    expect(undo).toBeDisabled();
    expect(redo).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Выбрать блок «Действие» · a' }));
    const name = await screen.findByRole('textbox', { name: 'Название' });
    fireEvent.change(name, { target: { value: 'Edited' } });
    fireEvent.blur(name);
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    });
    expect(undo).toBeEnabled();
    await userEvent.click(undo);
    expect(undo).toBeDisabled();
    expect(redo).toBeEnabled();
    await userEvent.click(redo);
    fireEvent.keyDown(window, { key: 's', ctrlKey: true });
    await waitFor(() => {
      expect(onSave).toHaveBeenCalledTimes(1);
    });
    expect((onSave.mock.calls[0]?.[0] as ProcessBody).nodes[0]?.name).toBe('Edited');
  });

  it('uses the list, palette dialog and inspector sheet on the narrow layout', async () => {
    stubMatchMedia(true);
    renderWorkspace({ body, onSave: vi.fn() });

    expect(screen.getByRole('heading', { name: 'Блоки по порядку' })).toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: 'Добавить блок' }));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByText('Блоки процесса')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Закрыть' }));

    await userEvent.click(screen.getByRole('button', { name: 'Выбрать блок «Действие» · a' }));
    await waitFor(() => {
      expect(screen.getByText('Параметры узла')).toBeInTheDocument();
    });
  });

  it.each([false, true])('does not steal inspector input focus (narrow=%s)', async (narrow) => {
    stubMatchMedia(narrow);
    renderWorkspace({ body, onSave: vi.fn() });
    screen.getByTestId('canvas-node-a').focus();
    await userEvent.keyboard('{ArrowDown}{Enter}');
    const identifier = await screen.findByRole('textbox', { name: 'Идентификатор' });
    await userEvent.click(identifier);
    await userEvent.type(identifier, '_renamed');
    expect(identifier).toHaveFocus();
  });
});
import { mockPluginIdentity } from '@/mocks/db';

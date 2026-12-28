import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { useState } from 'react';
import { beforeEach, expect, it, vi } from 'vitest';
import { createRouterMock, appShellMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { api, ApiError, type RunDetail } from '@/api';
import { Route } from './runs.$id';
import { I18nProvider } from '@/i18n/I18nProvider';

const routeParams = vi.hoisted(() => ({ id: 'run-1' }));
vi.mock('@tanstack/react-router', () =>
  createRouterMock({ pathname: '/runs/run-1', params: routeParams }),
);
vi.mock('@/components/urm/app-shell', () => appShellMock);
vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).createApiMock(importOriginal, {
    getRun: vi.fn(),
    getRunGraph: vi.fn(),
    getRunFormWait: vi.fn(),
    submitRunForm: vi.fn(),
    getRunDecisions: vi.fn(),
    submitRunDecision: vi.fn(),
    getRunStepLogs: vi.fn().mockResolvedValue({
      items: [],
      has_more: false,
      next_after: null,
      attempt: 1,
      log_cleaned_at: null,
      output_cleaned_at: null,
    }),
    getRunToolResults: vi.fn().mockResolvedValue({
      items: [],
      run_id: 'run-1',
      step_id: 'legacy-step',
      attempt: 1,
      cleaned_at: null,
    }),
    cancelRun: vi.fn(),
    subscribeRunEvents: vi.fn(() => vi.fn()),
  }),
);
const session = vi.hoisted(() => ({ permissions: ['runs.read'] }));
vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({ can: (permission: string) => session.permissions.includes(permission) }),
}));

const workspaceRender = vi.hoisted(() => vi.fn());
vi.mock('@/components/urm/canvas/canvas-workspace', () => ({
  ProcessWorkspace: GraphFixture,
}));
function GraphFixture(props: unknown) {
  workspaceRender(props);
  const [value, setValue] = useState('start');
  return (
    <input
      aria-label="graph selection"
      value={value}
      onChange={(event) => {
        setValue(event.target.value);
      }}
    />
  );
}
const graphBody = {
  schema_version: 1 as const,
  start: 'saved',
  nodes: [{ id: 'saved', type: 'set' as const, values: {} }],
  edges: [],
};

const detail: RunDetail = {
  run: {
    id: 'run-1',
    workflow_type: 'template',
    template_name: null,
    template_revision: null,
    template_run_request_id: null,
    schedule_id: null,
    is_dry_run: false,
    source_id: null,
    source_name: null,
    status: 'failed',
    started_at: '2026-10-01T09:00:00Z',
    finished_at: '2026-10-01T09:01:00Z',
    error: 'Directory rejected the group membership change',
    cancel_requested_at: null,
    cancel_requested_by: null,
    payload_cleaned_at: null,
    payload_cleanup_available: false,
    payload_cleanup_unavailable_reason: null,
    temporal_workflow_id: 'workflow-technical-id',
    temporal_run_id: 'temporal-technical-id',
  },
  steps: [],
};

beforeEach(() => {
  routeParams.id = 'run-1';
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  session.permissions = ['runs.read'];
  vi.mocked(api.getRun).mockResolvedValue(detail);
  vi.mocked(api.getRunGraph).mockReset().mockResolvedValue({ body: graphBody });
  vi.mocked(api.getRunDecisions).mockResolvedValue({ items: [] });
});

function withGraphRun() {
  session.permissions.push('templates.publish');
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: {
      ...detail.run,
      template_name: 'changed-process',
      template_revision: 7,
      template_run_request_id: 'request-1',
    },
  });
}

it('keeps the run graph after the timeline, read-only and mounted across disclosure toggles', async () => {
  withGraphRun();
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: {
      ...detail.run,
      template_name: 'changed-process',
      template_revision: 7,
      template_run_request_id: 'request-1',
    },
    steps: [
      {
        id: 'step-graph',
        name: 'Saved step',
        node_id: 'saved',
        phase: 'execution',
        form_wait_id: null,
        status: 'succeeded',
        attempt: 1,
        max_attempts: 1,
        started_at: detail.run.started_at,
        finished_at: detail.run.finished_at,
        detail: null,
        inputs: null,
        outputs: null,
        attempts: [],
      },
    ],
  });
  renderRoutePage({ Route }, { withSession: false });
  const selection = await screen.findByRole('textbox', { name: 'graph selection', hidden: true });
  expect(api.getRunGraph).toHaveBeenCalledExactlyOnceWith('run-1');
  expect(workspaceRender).toHaveBeenCalledWith(
    expect.objectContaining({ body: graphBody, readOnly: true, statuses: { saved: 'succeeded' } }),
  );
  const graphTab = screen.getByRole('tab', { name: 'Граф' });
  const stepsTab = screen.getByRole('tab', { name: 'Шаги' });
  expect(stepsTab).toHaveAttribute('aria-selected', 'true');
  expect(graphTab).toHaveAttribute('aria-selected', 'false');
  await userEvent.click(graphTab);
  expect(graphTab).toHaveAttribute('aria-selected', 'true');
  await userEvent.clear(selection);
  await userEvent.type(selection, 'selected-node');
  await userEvent.click(stepsTab);
  await userEvent.click(graphTab);
  expect(screen.getByRole('textbox', { name: 'graph selection' })).toBe(selection);
  expect(selection).toHaveValue('selected-node');
});

it.each([404, 410])(
  'handles missing or removed run graph payloads (%s) without reconstructing current content',
  async (status) => {
    withGraphRun();
    vi.mocked(api.getRunGraph).mockRejectedValue(new ApiError(status, 'private backend detail'));
    renderRoutePage({ Route }, { withSession: false });
    await waitFor(() => {
      expect(api.getRunGraph).toHaveBeenCalledExactlyOnceWith('run-1');
    });
    expect(
      await screen.findByText(status === 404 ? 'Граф недоступен.' : 'Данные выполнения удалены.'),
    ).toBeInTheDocument();
    expect(workspaceRender).not.toHaveBeenCalled();
    expect(screen.queryByText('private backend detail')).not.toBeInTheDocument();
  },
);

it.each(['source', 'cleaned', 'permission'] as const)(
  'does not request a run graph for %s',
  async (reason) => {
    withGraphRun();
    if (reason === 'source')
      vi.mocked(api.getRun).mockResolvedValue({
        ...detail,
        run: { ...detail.run, workflow_type: 'urm.sync-source' },
      });
    if (reason === 'cleaned')
      vi.mocked(api.getRun).mockResolvedValue({
        ...detail,
        run: {
          ...detail.run,
          template_run_request_id: 'request-1',
          payload_cleaned_at: '2026-10-01T10:00:00Z',
        },
      });
    if (reason === 'permission') session.permissions = ['runs.read'];
    renderRoutePage({ Route }, { withSession: false });
    await screen.findByRole('heading', { name: 'Шаги' });
    expect(api.getRunGraph).not.toHaveBeenCalled();
    expect(workspaceRender).not.toHaveBeenCalled();
  },
);

it('offers retry for a transient run graph failure', async () => {
  withGraphRun();
  vi.mocked(api.getRunGraph)
    .mockRejectedValueOnce(new ApiError(503, 'private backend detail'))
    .mockResolvedValue({ body: graphBody });
  renderRoutePage({ Route }, { withSession: false });
  await userEvent.click(await screen.findByRole('tab', { name: 'Граф' }));
  await userEvent.click(await screen.findByRole('button', { name: 'Повторить', hidden: true }));
  expect(
    await screen.findByRole('textbox', { name: 'graph selection', hidden: true }),
  ).toBeInTheDocument();
  expect(api.getRunGraph).toHaveBeenCalledTimes(2);
});

it('shows a readable problem and keeps the exact technical message available on demand', async () => {
  renderRoutePage({ Route }, { withSession: false });
  expect(
    await screen.findByText('Откройте шаг и его журнал: там причина отказа и номера попыток.'),
  ).toBeVisible();
  const technical = screen.getByText('Directory rejected the group membership change');
  expect(technical).not.toBeVisible();
  const summary = technical.closest('details')?.querySelector('summary');
  if (!summary) throw new Error('Run technical disclosure missing');
  await userEvent.click(summary);
  expect(technical).toBeVisible();
  expect(screen.getByText('workflow-technical-id', { exact: false })).not.toBeVisible();
});

it('keeps a raw step failure inside the technical disclosure', async () => {
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    steps: [
      {
        id: 'step-raw',
        name: 'Переместить пользователя',
        node_id: 'plan_move',
        phase: 'execution',
        form_wait_id: null,
        status: 'failed',
        attempt: 1,
        max_attempts: 1,
        started_at: detail.run.started_at,
        finished_at: detail.run.finished_at,
        detail: 'Activity task failed',
        inputs: null,
        outputs: null,
        attempts: [],
      },
    ],
  });
  renderRoutePage({ Route }, { withSession: false });
  expect(
    await screen.findByText('Откройте шаг и его журнал: там причина отказа и номера попыток.'),
  ).toBeVisible();
  expect(await screen.findByText('Шаг «Переместить пользователя»')).toBeVisible();
  const raw = screen.getByText('Activity task failed');
  expect(raw).not.toBeVisible();
  const summary = raw.closest('details')?.querySelector('summary');
  if (!summary) throw new Error('Run technical disclosure missing');
  await userEvent.click(summary);
  expect(raw).toBeVisible();
});

it('names the failed step and the action for an uncertain access effect', async () => {
  const step = {
    id: 'step-grant',
    name: 'Выдать доступ',
    node_id: 'grant_access',
    phase: 'execution' as const,
    form_wait_id: null,
    status: 'failed' as const,
    attempt: 1,
    max_attempts: 1,
    started_at: detail.run.started_at,
    finished_at: detail.run.finished_at,
    detail: 'Действие не завершилось: AccessEffectUncertain',
    inputs: null,
    outputs: null,
    attempts: [],
  };
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    steps: [step],
    run: { ...detail.run, status: 'failed' },
  });
  renderRoutePage({ Route }, { withSession: false });

  expect(await screen.findByText('Шаг «Выдать доступ»')).toBeVisible();
  expect(screen.getByText(/Не удалось подтвердить результат выдачи доступа/)).toBeVisible();
  const raw = screen.getByText('Действие не завершилось: AccessEffectUncertain');
  expect(raw).not.toBeVisible();
  const summary = raw.closest('details')?.querySelector('summary');
  if (!summary) throw new Error('Run technical disclosure missing');
  await userEvent.click(summary);
  expect(raw).toBeVisible();
});

it.each([
  ['KeycloakReadOnly', 'В источнике Keycloak запрещены изменения.'],
  ['KeycloakAccessDenied', 'Проверьте realm, client ID'],
  ['KeycloakUncertainEffect', 'Keycloak мог применить изменение.'],
])('gives an actionable next step for %s', async (code, advice) => {
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    steps: [
      {
        id: 'step-keycloak',
        name: 'Сбросить OTP',
        node_id: 'reset_otp',
        phase: 'execution',
        form_wait_id: null,
        status: 'failed',
        attempt: 1,
        max_attempts: 1,
        started_at: detail.run.started_at,
        finished_at: detail.run.finished_at,
        detail: `Действие не завершилось: ${code}`,
        inputs: null,
        outputs: null,
        attempts: [],
      },
    ],
  });
  renderRoutePage({ Route }, { withSession: false });
  expect(await screen.findByText((text) => text.startsWith(advice))).toBeVisible();
});

it('does not request a run without runs.read', async () => {
  session.permissions = [];
  renderRoutePage({ Route }, { withSession: false });
  await screen.findByText('runs.read', { exact: false });
  expect(api.getRun).not.toHaveBeenCalled();
});

it('discovers the protected answer panel from actual step wait identity, not the current template', async () => {
  const step = {
    id: 'step-a',
    name: 'Answer A',
    node_id: 'a',
    phase: 'execution' as const,
    form_wait_id: 'wait-a',
    status: 'running' as const,
    attempt: 1,
    max_attempts: 1,
    started_at: detail.run.started_at,
    finished_at: null,
    detail: null,
    inputs: null,
    outputs: null,
    attempts: [],
  };
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    steps: [step],
    run: { ...detail.run, status: 'running', error: null, finished_at: null },
  });
  vi.mocked(api.getRunFormWait).mockResolvedValue({
    wait_id: 'wait-a',
    run_id: 'run-1',
    step_id: 'step-a',
    node_id: 'a',
    attempt: 1,
    status: 'waiting',
    revision: 1,
    delivery_revision: 0,
    submission_id: null,
    deadline_at: null,
    opened_at: detail.run.started_at,
    outcome: null,
    values: null,
    temporal_workflow_id: detail.run.temporal_workflow_id,
    temporal_run_id: detail.run.temporal_run_id,
    schema: {
      type: 'object',
      title: 'Pinned',
      properties: { count: { type: 'integer', title: 'Pinned count', default: 7 } },
      required: [],
      additionalProperties: false,
    },
  });
  renderRoutePage({ Route }, { withSession: false });
  expect(await screen.findByRole('heading', { name: 'Ответ: Answer A' })).toBeVisible();
  expect(await screen.findByLabelText('Pinned count', { exact: false })).toHaveValue(7);
  expect(api.getRunFormWait).toHaveBeenCalledWith('run-1', 'wait-a');
});

it('opens an accepted run independently of the mutable current process and keeps step logs usable', async () => {
  session.permissions.push('templates.publish');
  const attempt = {
    id: 'attempt-1',
    attempt: 1,
    max_attempts: 1,
    status: 'failed' as const,
    started_at: detail.run.started_at,
    finished_at: detail.run.finished_at,
    detail: 'Recorded failure',
    inputs: {},
    outputs: {},
  };
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: {
      ...detail.run,
      template_name: 'changed-process',
      template_revision: 7,
      template_run_request_id: 'request-1',
    },
    steps: [
      {
        ...attempt,
        id: 'legacy-step',
        name: 'Recorded step',
        node_id: 'check',
        phase: 'execution',
        form_wait_id: null,
        attempts: [attempt],
      },
    ],
  });
  renderRoutePage({ Route }, { withSession: false });
  expect(await screen.findByRole('heading', { name: 'Шаги' })).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: /Recorded step/ }));
  await waitFor(() => {
    expect(api.getRunStepLogs).toHaveBeenCalledWith(
      'run-1',
      'legacy-step',
      expect.objectContaining({ attempt: 1 }),
      expect.anything(),
    );
  });
});

it.each(['succeeded', 'canceled', 'running'] as const)(
  'reopens a %s run without fetching finalized retained form waits',
  async (status) => {
    vi.mocked(api.getRunFormWait).mockRejectedValue(new ApiError(409, 'terminal fence'));
    vi.mocked(api.getRun).mockResolvedValue({
      ...detail,
      run: {
        ...detail.run,
        status,
        error: null,
        finished_at: status === 'running' ? null : detail.run.finished_at,
      },
      steps: [
        {
          id: 'step-a',
          name: 'Answer A',
          node_id: 'a',
          phase: 'execution',
          form_wait_id: 'wait-a',
          status: status === 'canceled' ? 'failed' : 'succeeded',
          attempt: 1,
          max_attempts: 1,
          started_at: detail.run.started_at,
          finished_at: detail.run.finished_at,
          detail: null,
          inputs: null,
          outputs: null,
          attempts: [],
        },
      ],
    });
    renderRoutePage({ Route }, { withSession: false });
    await screen.findByRole('heading', { name: 'Ответ: Answer A' });
    expect(
      await screen.findByText(
        status !== 'canceled'
          ? 'Ответ принят. Повторное заполнение недоступно.'
          : 'Ожидание завершено. Ответ больше не принимается.',
      ),
    ).toBeVisible();
    expect(api.getRunFormWait).not.toHaveBeenCalled();
    expect(screen.queryByRole('button', { name: 'Повторить' })).not.toBeInTheDocument();
  },
);

it('retains cancellation confirmation and does not cancel on opening the action', async () => {
  session.permissions.push('runs.cancel');
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: { ...detail.run, status: 'running', error: null, finished_at: null },
  });
  renderRoutePage({ Route }, { withSession: false });
  await userEvent.click(await screen.findByRole('button', { name: /Действия/ }));
  await userEvent.click(await screen.findByRole('menuitem', { name: /Отменить/ }));
  const dialog = await screen.findByRole('dialog');
  expect(dialog).toBeVisible();
  expect(dialog).toHaveTextContent('Компенсация запускается только для действий');
  expect(dialog).toHaveTextContent(
    'Компенсируются только действия с объявленным undo; действие без undo остаётся применённым.',
  );
  expect(dialog).toHaveTextContent(
    'Необратимые и неподтверждённые внешние эффекты могут сохраниться',
  );
  await waitFor(() => {
    expect(api.cancelRun).not.toHaveBeenCalled();
  });
});

const decisionWait = {
  wait_id: 'wait-d1',
  run_id: 'run-1',
  node_id: 'approve-node',
  occurrence: 1,
  kind: 'approval' as const,
  status: 'waiting' as const,
  revision: 3,
  action: null,
  opened_at: '2026-10-01T09:00:00Z',
  deadline_at: null,
  allowed_actions: ['approve'],
};

function liveRunWithDecision() {
  session.permissions.push('runs.decide');
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: { ...detail.run, status: 'running', error: null, finished_at: null },
  });
  vi.mocked(api.getRunDecisions).mockResolvedValue({ items: [decisionWait] });
}

it('keeps one decision panel through graph refetch, completion and run change', async () => {
  session.permissions.push('runs.decide', 'templates.publish');
  let completed = false;
  vi.mocked(api.getRun).mockImplementation((id) =>
    Promise.resolve({
      ...detail,
      run: {
        ...detail.run,
        id,
        status: completed ? 'succeeded' : 'running',
        error: null,
        finished_at: completed ? '2026-10-01T09:01:00Z' : null,
        template_run_request_id: 'request-1',
      },
    }),
  );
  vi.mocked(api.getRunDecisions).mockImplementation((id) =>
    Promise.resolve({
      items: [
        {
          ...decisionWait,
          run_id: id,
          status: completed ? 'completed' : 'waiting',
          action: completed ? 'approve' : null,
        },
      ],
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const Component = (Route as unknown as { options: { component: () => React.ReactNode } }).options
    .component;
  const view = render(
    <QueryClientProvider client={client}>
      <I18nProvider>
        <Component />
      </I18nProvider>
    </QueryClientProvider>,
  );
  await screen.findByRole('heading', { name: 'Ожидание решения' });
  const graph = await screen.findByRole('textbox', { name: 'graph selection', hidden: true });
  fireEvent.change(graph, { target: { value: 'selected-run-1' } });
  expect(graph).toHaveValue('selected-run-1');
  for (let i = 0; i < 3; i++) {
    await act(async () => {
      await client.invalidateQueries({ queryKey: ['runs', 'run-1'], exact: true });
    });
    expect(screen.getAllByRole('heading', { name: 'Ожидание решения' })).toHaveLength(1);
    expect(screen.getAllByRole('button', { name: 'Согласовать' })).toHaveLength(1);
  }
  completed = true;
  await act(async () => {
    await client.invalidateQueries({ queryKey: ['runs', 'run-1'], exact: true });
    await client.invalidateQueries({ queryKey: ['run-decisions', 'run-1'] });
  });
  await waitFor(() => {
    expect(screen.queryByRole('button', { name: 'Согласовать' })).not.toBeInTheDocument();
  });
  expect(screen.getAllByRole('heading', { name: 'Ожидание решения' })).toHaveLength(1);
  completed = false;
  routeParams.id = 'run-2';
  view.rerender(
    <QueryClientProvider client={client}>
      <I18nProvider>
        <Component />
      </I18nProvider>
    </QueryClientProvider>,
  );
  await waitFor(() => {
    expect(api.getRunDecisions).toHaveBeenCalledWith('run-2');
  });
  await waitFor(() => {
    expect(screen.getAllByRole('button', { name: 'Согласовать' })).toHaveLength(1);
  });
  expect(screen.getAllByRole('heading', { name: 'Ожидание решения' })).toHaveLength(1);
  expect(api.getRunGraph).toHaveBeenCalledWith('run-2');
  await waitFor(() => {
    expect(screen.getByRole('textbox', { name: 'graph selection', hidden: true })).toHaveValue(
      'start',
    );
  });
});

it('shows the open decision wait on the run page and posts the permitted action', async () => {
  liveRunWithDecision();
  vi.mocked(api.getRunDecisions)
    .mockResolvedValueOnce({ items: [decisionWait] })
    .mockResolvedValue({
      items: [{ ...decisionWait, status: 'decided', revision: 4, action: 'approve' }],
    });
  vi.mocked(api.submitRunDecision).mockResolvedValue({
    ...decisionWait,
    status: 'decided',
    revision: 4,
    action: 'approve',
  });
  renderRoutePage({ Route }, { withSession: false });

  expect(await screen.findByRole('heading', { name: 'Ожидание решения' })).toBeVisible();
  expect(screen.getAllByRole('heading', { name: 'Ожидание решения' })).toHaveLength(1);
  expect(screen.getAllByRole('button', { name: 'Согласовать' })).toHaveLength(1);
  expect(api.getRunDecisions).toHaveBeenCalledExactlyOnceWith('run-1');
  await userEvent.click(screen.getByRole('button', { name: 'Согласовать' }));
  expect(await screen.findByText('Решение записано')).toBeVisible();
  const call = vi.mocked(api.submitRunDecision).mock.calls[0];
  expect(call?.[0]).toBe('run-1');
  expect(call?.[1]).toBe('wait-d1');
  expect(call?.[2].action).toBe('approve');
  expect(call?.[2].expected_revision).toBe(3);
  expect(call?.[2].decision_id).toMatch(
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
  );
  expect(api.submitRunDecision).toHaveBeenCalledTimes(1);
});

it.each([false, true])(
  'keeps distinct decision waits in one panel with steps=%s',
  async (withStep) => {
    liveRunWithDecision();
    vi.mocked(api.getRunDecisions).mockResolvedValue({
      items: [decisionWait, { ...decisionWait, wait_id: 'wait-d2', node_id: 'another-node' }],
    });
    if (withStep) {
      vi.mocked(api.getRun).mockResolvedValue({
        ...detail,
        run: { ...detail.run, status: 'running', error: null, finished_at: null },
        steps: [
          runStep({
            id: 'step-1',
            node_id: 'executed-node',
            phase: 'execution',
            status: 'succeeded',
          }),
        ],
      });
    }
    renderRoutePage({ Route }, { withSession: false });
    expect(await screen.findByRole('heading', { name: 'Ожидание решения' })).toBeVisible();
    expect(screen.getAllByRole('heading', { name: 'Ожидание решения' })).toHaveLength(1);
    expect(screen.getAllByRole('button', { name: 'Согласовать' })).toHaveLength(2);
    expect(screen.getByText('approve-node')).toBeVisible();
    expect(screen.getByText('another-node')).toBeVisible();
  },
);

it('does not invent the runs.decide right on the run page', async () => {
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: { ...detail.run, status: 'running', error: null, finished_at: null },
  });
  vi.mocked(api.getRunDecisions).mockResolvedValue({ items: [decisionWait] });
  renderRoutePage({ Route }, { withSession: false });

  expect(
    await screen.findByText('Нет права принимать решения по ожиданиям запуска.'),
  ).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Согласовать' })).not.toBeInTheDocument();
  expect(api.submitRunDecision).not.toHaveBeenCalled();
});

it('closes decision actions as soon as cancellation is requested', async () => {
  liveRunWithDecision();
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: {
      ...detail.run,
      status: 'running',
      error: null,
      finished_at: null,
      cancel_requested_at: '2026-10-01T09:05:00Z',
      cancel_requested_by: { subject: 'operator', display_name: 'Оператор' },
    },
  });
  renderRoutePage({ Route }, { withSession: false });

  expect(
    await screen.findByText(
      'Запуск завершён, отменяется или его данные очищены: решения не принимаются.',
    ),
  ).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Согласовать' })).not.toBeInTheDocument();
  expect(api.submitRunDecision).not.toHaveBeenCalled();
});

function runStep(input: {
  id: string;
  node_id: string;
  phase: 'execution' | 'compensation';
  status: 'planned' | 'running' | 'succeeded' | 'failed';
  detail?: string | null;
  inputs?: unknown;
  outputs?: unknown;
}) {
  return {
    name: input.node_id,
    form_wait_id: null,
    attempt: 1,
    max_attempts: 1,
    started_at: '2026-10-01T09:00:00Z',
    finished_at: '2026-10-01T09:00:01Z',
    detail: input.detail ?? null,
    inputs: input.inputs ?? null,
    outputs: input.outputs ?? null,
    attempts: [],
    ...input,
  };
}

it('does not present successful execution as an unconfirmed compensation', async () => {
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: { ...detail.run, status: 'succeeded', error: null, cancel_requested_at: null },
    steps: [runStep({ id: 'e-1', node_id: 'start', phase: 'execution', status: 'succeeded' })],
  });
  renderRoutePage({ Route }, { withSession: false });

  expect(await screen.findByRole('heading', { name: 'Шаги' })).toBeVisible();
  expect(screen.queryByRole('heading', { name: 'Результаты компенсации' })).not.toBeInTheDocument();
});

it.each([
  ['running', 'Отмена запрошена', 'Temporal останавливает шаги не сразу.'],
  [
    'canceled',
    'Запуск остановлен по запросу отмены',
    'Остановка не равна откату: результаты компенсации перечислены ниже.',
  ],
  [
    'failed',
    'Запуск остановлен с ошибкой после запроса отмены',
    'Причина отказа записана в шаге с ошибкой; компенсация могла не выполниться.',
  ],
  [
    'succeeded',
    'Запуск завершился успешно до применения отмены',
    'Отмена не остановила работу: проверьте результат запуска.',
  ],
] as const)(
  'explains the cancellation request honestly for a %s run',
  async (status, headline, hint) => {
    vi.mocked(api.getRun).mockResolvedValue({
      ...detail,
      run: {
        ...detail.run,
        status,
        error: status === 'failed' ? detail.run.error : null,
        finished_at: status === 'running' ? null : detail.run.finished_at,
        cancel_requested_at: '2026-10-01T09:05:00Z',
        cancel_requested_by: { subject: 'operator', display_name: 'Оператор' },
      },
    });
    renderRoutePage({ Route }, { withSession: false });

    expect(await screen.findByText(headline, { exact: false })).toBeVisible();
    expect(screen.getByText(hint, { exact: false })).toBeVisible();
    if (status !== 'running') {
      expect(screen.queryByText('Temporal останавливает шаги не сразу.')).not.toBeInTheDocument();
    }
  },
);

it('reports measured compensation outcomes and leaves unconfirmed effects unclaimed', async () => {
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: {
      ...detail.run,
      status: 'canceled',
      error: null,
      finished_at: '2026-10-01T09:06:00Z',
      cancel_requested_at: '2026-10-01T09:05:00Z',
      cancel_requested_by: { subject: 'operator', display_name: 'Оператор' },
    },
    steps: [
      runStep({ id: 'e-1', node_id: 'grant-access', phase: 'execution', status: 'succeeded' }),
      runStep({ id: 'e-2', node_id: 'send-mail', phase: 'execution', status: 'succeeded' }),
      runStep({ id: 'e-3', node_id: 'write-audit', phase: 'execution', status: 'succeeded' }),
      runStep({
        id: 'e-4',
        node_id: 'create-user',
        phase: 'execution',
        status: 'failed',
        detail: 'Действие не завершилось: ExecutableIdentityMismatch',
      }),
      runStep({ id: 'c-1', node_id: 'grant-access', phase: 'compensation', status: 'succeeded' }),
      runStep({
        id: 'c-2',
        node_id: 'send-mail',
        phase: 'compensation',
        status: 'failed',
        detail: 'Действие не завершилось: CompensationUnavailable',
      }),
    ],
  });
  renderRoutePage({ Route }, { withSession: false });

  expect(await screen.findByRole('heading', { name: 'Результаты компенсации' })).toBeVisible();
  expect(screen.getByText('Восстановлено: 1 · Не удалось: 1 · Не подтверждено: 2')).toBeVisible();
  expect(screen.getByText('В журнале нет записи компенсации для этого шага.')).toBeVisible();
  expect(
    screen.getByText('Шаг завершился ошибкой; его внешний эффект не подтверждён.'),
  ).toBeVisible();
  expect(screen.getByText('Действие не завершилось: CompensationUnavailable')).toBeVisible();
  expect(screen.getByText('Внешний эффект действия может сохраниться.')).toBeVisible();
});

it('keeps a failed compensation out of the run failure advice', async () => {
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: {
      ...detail.run,
      status: 'failed',
      finished_at: '2026-10-01T09:06:00Z',
      cancel_requested_at: '2026-10-01T09:05:00Z',
    },
    steps: [
      runStep({
        id: 'e-1',
        node_id: 'create-user',
        phase: 'execution',
        status: 'failed',
        detail: 'Действие не завершилось: AccessEffectUncertain',
      }),
      runStep({
        id: 'c-1',
        node_id: 'grant-access',
        phase: 'compensation',
        status: 'failed',
        detail: 'Действие не завершилось: CompensationUnavailable',
      }),
    ],
  });
  renderRoutePage({ Route }, { withSession: false });

  expect(await screen.findByText('Шаг «create-user»')).toBeVisible();
  expect(screen.queryByText('Шаг «grant-access»')).not.toBeInTheDocument();
});

it('keeps compensation statuses visible but shows no payload after cleanup', async () => {
  vi.mocked(api.getRun).mockResolvedValue({
    ...detail,
    run: {
      ...detail.run,
      status: 'canceled',
      error: null,
      finished_at: '2026-10-01T09:06:00Z',
      cancel_requested_at: '2026-10-01T09:05:00Z',
      payload_cleaned_at: '2026-10-01T10:00:00Z',
    },
    steps: [
      runStep({
        id: 'e-1',
        node_id: 'grant-access',
        phase: 'execution',
        status: 'succeeded',
        inputs: { 'payload-input': 'secret-body' },
      }),
      runStep({ id: 'c-1', node_id: 'grant-access', phase: 'compensation', status: 'succeeded' }),
    ],
  });
  renderRoutePage({ Route }, { withSession: false });

  const heading = await screen.findByRole('heading', { name: 'Результаты компенсации' });
  expect(heading).toBeVisible();
  const summaryPanel = heading.closest('section');
  if (!summaryPanel) throw new Error('Compensation panel missing');
  expect(within(summaryPanel).getByText('Восстановлено', { exact: true })).toBeVisible();
  expect(screen.queryByText('secret-body')).not.toBeInTheDocument();
});

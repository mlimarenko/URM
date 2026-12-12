import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ComponentProps, ReactNode } from 'react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import {
  ApiError,
  type ResourceBatchOperationTicket,
  type ResourceBatchRetryInput,
  type ResourceOperationSpec,
  type ResourceTypeSpec,
} from '@/api';
import type {
  ResourceBatchItem,
  ResourceBatchRound,
  ResourceBatchRoundMember,
} from '@/api/resource-batches';
import { I18nProvider } from '@/i18n/I18nProvider';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import { renderWithProviders } from '@/test/render';
import { ResourceBatchPanel } from './resource-batch-panel';

const calls = vi.hoisted(() => ({
  createResourceBatch: vi.fn(),
  getResourceBatch: vi.fn(),
  confirmResourceBatch: vi.fn(),
  stopResourceBatch: vi.fn(),
  retryResourceBatch: vi.fn(),
}));
vi.mock('@/api', async (importOriginal) => ({ ...(await importOriginal<object>()), api: calls }));

const target = { kind: 'collection' as const, ref: { source_id: 'source', resource_type: 'user' } };
const updateOperation: ResourceOperationSpec = {
  name: 'update',
  action: 'fixture.resource_update',
  permission: 'sources.manage',
  target: 'object',
  effect: 'write',
  idempotency: 'safe',
  guarantee: 'observed_precondition',
  managed_by: 'resource',
  attributes: ['name', 'description', 'related_resources'],
  expectation_attributes: [],
  secret_attributes: [],
  security_attributes: [],
  destination: 'none',
  destination_effect: 'none',
};
const createOperation: ResourceOperationSpec = {
  name: 'create',
  action: 'directory.create_user',
  permission: 'people.create',
  target: 'collection',
  effect: 'create',
  idempotency: 'unsafe',
  guarantee: 'create',
  managed_by: 'resource',
  attributes: ['login_names'],
  expectation_attributes: [],
  secret_attributes: ['password'],
  security_attributes: [],
  destination: 'none',
  destination_effect: 'none',
};
const deleteOperation: ResourceOperationSpec = {
  name: 'delete',
  action: 'directory.delete_object',
  permission: 'sources.manage',
  target: 'object',
  effect: 'destructive',
  idempotency: 'unsafe',
  guarantee: 'backend_atomic',
  managed_by: 'resource',
  attributes: [],
  expectation_attributes: [],
  secret_attributes: [],
  security_attributes: [],
  destination: 'none',
  destination_effect: 'none',
};
const userType: ResourceTypeSpec = {
  name: 'user',
  title: 'User',
  identity_attribute: 'id',
  read: { list: true, get: true, search: true },
  operations: [createOperation, updateOperation, deleteOperation],
  attributes: [],
};
const groupType: ResourceTypeSpec = {
  name: 'group',
  title: 'Group',
  identity_attribute: 'id',
  read: { list: true, get: true, search: true },
  operations: [createOperation],
  attributes: [],
};
const types = [userType, groupType];
const selection = [
  {
    kind: 'request' as const,
    request: {
      target,
      operation: 'update',
      required_guarantee: 'observed_precondition' as const,
      destination: null,
    },
  },
];
function renderRerenderable(ui: ReactNode) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const session: SessionValue = { me: null, query: {} as SessionValue['query'], can: () => true };
  return render(ui, {
    wrapper: ({ children }) => (
      <QueryClientProvider client={client}>
        <I18nProvider>
          <SessionContext.Provider value={session}>{children}</SessionContext.Provider>
        </I18nProvider>
      </QueryClientProvider>
    ),
  });
}
const person = (external_id: string) => ({
  kind: 'request' as const,
  request: {
    target: {
      kind: 'object' as const,
      ref: { source_id: 'source', resource_type: 'user', external_id },
    },
    operation: 'update',
    required_guarantee: 'observed_precondition' as const,
    destination: null,
  },
});

it('keeps selection identity across explorer reorder', async () => {
  const alice = person('alice');
  const bob = person('bob');
  const view = renderRerenderable(
    <ResourceBatchPanel
      types={types}
      sourceName="directory"
      sourceId="source"
      selection={[alice, bob]}
    />,
  );
  await userEvent.click(screen.getByRole('checkbox', { name: /alice/ }));
  view.rerender(
    <ResourceBatchPanel
      types={types}
      sourceName="directory"
      sourceId="source"
      selection={[bob, alice]}
    />,
  );
  await userEvent.click(screen.getByRole('button', { name: 'Plan batch' }));
  await waitFor(() => {
    expect(calls.createResourceBatch).toHaveBeenCalledWith(
      'directory',
      expect.objectContaining({ items: [bob] }),
    );
  });
});
const ticket = (status: ResourceBatchOperationTicket['status']): ResourceBatchOperationTicket => ({
  id: status,
  source_id: 'source',
  status,
  source_name: 'directory',
  target,
  operation: 'update',
  guarantee: 'observed_precondition',
  plan: {
    guarantee: 'observed_precondition' as const,
    allowed_attributes: ['password'],
    preconditions: {},
    serialization: 'urm_object' as const,
    limitations: ['external_writer_race' as const],
    destination: null,
    changes: [
      { attribute: 'password', before: 'SECRET-BEFORE', after: 'SECRET-AFTER', redacted: true },
    ],
  },
  error: null,
  result: null,
  temporal_run_id: null,
});
const item = (id: string, status: ResourceBatchOperationTicket['status']) => ({
  id,
  ordinal: Number(id),
  target,
  operation: 'update',
  attempts: [
    {
      id: `attempt-${id}`,
      ordinal: 1,
      operation_id: `operation-${id}`,
      planning_failure: null,
      ticket: ticket(status),
    },
  ],
});
const createTicket = (
  status: ResourceBatchOperationTicket['status'],
  state?: { enabled: boolean },
): ResourceBatchOperationTicket => ({
  ...ticket(status),
  operation: 'create',
  guarantee: 'create',
  plan: {
    guarantee: 'create',
    allowed_attributes: ['login_names'],
    preconditions: {},
    serialization: 'urm_object',
    limitations: [],
    destination: null,
    changes: [],
    ...(state ? { initial_account_state: state } : {}),
  },
});
const createItem = (
  id: string,
  status: ResourceBatchOperationTicket['status'],
  state?: { enabled: boolean },
) => ({
  ...item(id, status),
  operation: 'create',
  attempts: [
    {
      id: `attempt-${id}`,
      ordinal: 1,
      operation_id: `operation-${id}`,
      planning_failure: null,
      ticket: createTicket(status, state),
    },
  ],
});
const batch = {
  id: 'batch',
  source_id: 'source',
  revision: 2,
  concurrency: 2,
  items: [item('1', 'succeeded'), item('2', 'unknown'), item('3', 'planned')],
  rounds: [
    {
      id: 'round',
      ordinal: 1,
      state: 'planned',
      members: [
        { item_id: '3', attempt_id: 'attempt-3', admission: 'denied', denial_code: 'denied' },
      ],
    },
  ],
};

type PanelProps = ComponentProps<typeof ResourceBatchPanel>;

/** Wire-shaped batch item; attempts stay untyped because the fail-closed tests feed malformed ones. */
type BatchItemFixture = Omit<ResourceBatchItem, 'attempts'> & { attempts: unknown[] };

const panel = (props: Partial<PanelProps> = {}) => (
  <ResourceBatchPanel types={types} sourceName="directory" sourceId="source" {...props} />
);

function renderBatchPanel(props: Partial<PanelProps> = {}) {
  return renderWithProviders(panel(props));
}

const pendingMember = (id: string): ResourceBatchRoundMember => ({
  item_id: id,
  attempt_id: `attempt-${id}`,
  admission: 'pending',
  denial_code: null,
});

const deniedMember = (id: string, denial_code: string): ResourceBatchRoundMember => ({
  item_id: id,
  attempt_id: `attempt-${id}`,
  admission: 'denied',
  denial_code,
});

function plannedBatch(
  overrides: {
    items?: BatchItemFixture[];
    members?: ResourceBatchRoundMember[];
    round?: Partial<ResourceBatchRound>;
  } = {},
) {
  const { items = batch.items, members = batch.rounds[0]?.members ?? [], round = {} } = overrides;
  return { ...batch, items, rounds: [{ ...batch.rounds[0], ...round, members }] };
}

function mockBatch(overrides?: Parameters<typeof plannedBatch>[0]) {
  const value = plannedBatch(overrides);
  calls.getResourceBatch.mockResolvedValue(value);
  return value;
}

async function openBatchConfirmation() {
  await userEvent.click(await screen.findByRole('button', { name: 'Confirm execution' }));
  return screen.getByRole('dialog');
}

async function submitBatchConfirmation(dialog: HTMLElement) {
  await userEvent.click(within(dialog).getByRole('button', { name: 'Confirm execution' }));
  await waitFor(() => {
    expect(calls.confirmResourceBatch).toHaveBeenCalledWith('directory', 'batch', {
      revision: 2,
      round_id: 'round',
    });
  });
}

async function confirmBatchRound() {
  await submitBatchConfirmation(await openBatchConfirmation());
}

async function planRetry() {
  await userEvent.click(await screen.findByRole('checkbox', { name: /^Plan retry 4 ·/ }));
  await userEvent.click(screen.getByRole('button', { name: 'Plan retry' }));
}

async function retryAfterRefresh() {
  await planRetry();
  await screen.findByRole('alert');
  await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => {
    expect(screen.getByRole('button', { name: 'Plan retry' })).toBeEnabled();
  });
  await userEvent.click(screen.getByRole('button', { name: 'Plan retry' }));
  await waitFor(() => {
    expect(calls.retryResourceBatch).toHaveBeenCalledTimes(2);
  });
}

it('fails closed when a planned operation is missing mandatory plan metadata', async () => {
  const broken = item('3', 'planned');
  const malformed = plannedBatch({
    items: [
      {
        ...broken,
        attempts: [
          { ...broken.attempts[0], ticket: { ...ticket('planned'), plan: { changes: [] } } },
        ],
      },
    ],
    members: [pendingMember('3')],
  });
  calls.getResourceBatch.mockResolvedValue(malformed);
  renderBatchPanel({ batchId: 'batch' });
  expect(
    await screen.findByText('Plan metadata is missing or invalid. Refresh before confirming.'),
  ).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Confirm execution' })).toBeDisabled();
  expect(calls.confirmResourceBatch).not.toHaveBeenCalled();
});

it('confirms a mixed planned batch while retaining its planning failure', async () => {
  const healthy = item('1', 'planned');
  const failed = item('2', 'planned');
  const plannedFailure = {
    ...failed,
    attempts: [
      { ...failed.attempts[0], operation_id: null, ticket: null, planning_failure: 'invalid' },
    ],
  };
  const mixed = plannedBatch({
    items: [healthy, plannedFailure],
    members: [pendingMember('1'), pendingMember('2')],
  });
  calls.getResourceBatch.mockResolvedValue(mixed);
  calls.confirmResourceBatch.mockResolvedValue(mixed);
  renderBatchPanel({ batchId: 'batch' });
  expect(await screen.findByText('Planning failed')).toBeInTheDocument();
  await confirmBatchRound();
  expect(screen.getByText('Planning failed')).toBeInTheDocument();
});

it('fails closed when a pending operation has no ticket', async () => {
  const pending = item('1', 'planned');
  mockBatch({
    items: [{ ...pending, attempts: [{ ...pending.attempts[0], ticket: null }] }],
    members: [pendingMember('1')],
  });
  renderBatchPanel({ batchId: 'batch' });
  expect(
    await screen.findByText('Plan metadata is missing or invalid. Refresh before confirming.'),
  ).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Confirm execution' })).toBeDisabled();
});

it('shows observed guarantees and external writer limitations in confirmation', async () => {
  mockBatch({ members: [pendingMember('3')] });
  renderBatchPanel({ batchId: 'batch' });
  const dialog = within(await openBatchConfirmation());
  expect(dialog.getAllByText(/observed_precondition/).length).toBeGreaterThan(0);
  expect(
    dialog.getAllByText(/An external writer can change the object between/).length,
  ).toBeGreaterThan(0);
  expect(dialog.getAllByText(/external writers are not blocked/).length).toBeGreaterThan(0);
});

it('shows a destructive delete with its identity and empty change list in confirmation', async () => {
  const doomedTarget = {
    kind: 'object' as const,
    ref: { source_id: 'source', resource_type: 'user', external_id: 'doomed' },
  };
  const deleteTicket = {
    ...ticket('planned'),
    operation: 'delete',
    guarantee: 'backend_atomic' as const,
    target: doomedTarget,
    plan: {
      guarantee: 'backend_atomic' as const,
      allowed_attributes: [],
      preconditions: { version: 'v1', expectations: {} },
      serialization: 'urm_object' as const,
      limitations: [],
      destination: null,
      changes: [],
    },
  };
  const doomed = {
    ...item('1', 'planned'),
    target: doomedTarget,
    operation: 'delete',
    attempts: [{ ...item('1', 'planned').attempts[0], ticket: deleteTicket }],
  };
  mockBatch({ items: [doomed], members: [pendingMember('1')] });
  renderBatchPanel({ batchId: 'batch' });
  const dialog = within(await openBatchConfirmation());
  expect(dialog.getAllByText(/delete \(directory\.delete_object\)/).length).toBeGreaterThan(0);
  expect(dialog.getAllByText(/source · user · doomed/).length).toBeGreaterThan(0);
  expect(dialog.getAllByText(/Destructive operation/).length).toBeGreaterThan(0);
  expect(dialog.getAllByText(/empty change list/).length).toBeGreaterThan(0);
});

it('shows the frozen initial account state policy in preview and final consent', async () => {
  mockBatch({
    items: [createItem('1', 'planned', { enabled: false })],
    members: [pendingMember('1')],
  });
  renderBatchPanel({ batchId: 'batch' });
  const policy = 'Initial account state policy: the account is created disabled';
  await screen.findByText(policy);
  await userEvent.click(screen.getByRole('button', { name: 'Confirm execution' }));
  expect(within(screen.getByRole('dialog')).getByText(policy)).toBeInTheDocument();
  expect(screen.queryByText(/the account is created enabled/)).not.toBeInTheDocument();
});

it('shows an enabled frozen initial account state policy', async () => {
  mockBatch({
    items: [createItem('1', 'planned', { enabled: true })],
    members: [pendingMember('1')],
  });
  renderBatchPanel({ batchId: 'batch' });
  expect(
    await screen.findByText('Initial account state policy: the account is created enabled'),
  ).toBeInTheDocument();
});

it('renders a historical account Create without recorded policy as not recorded, not disabled', async () => {
  mockBatch({ items: [createItem('1', 'planned')], members: [pendingMember('1')] });
  renderBatchPanel({ batchId: 'batch' });
  expect(
    await screen.findByText(
      'Initial account state policy: not recorded; the actual state is not inferred',
    ),
  ).toBeInTheDocument();
  expect(screen.queryByText(/the account is created disabled/)).not.toBeInTheDocument();
  expect(screen.queryByText(/the account is created enabled/)).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Confirm execution' }));
  expect(
    within(screen.getByRole('dialog')).getByText(
      'Initial account state policy: not recorded; the actual state is not inferred',
    ),
  ).toBeInTheDocument();
});

it('never attaches the account state policy to unrelated operations or collection creates', async () => {
  const groupTarget = {
    kind: 'collection' as const,
    ref: { source_id: 'source', resource_type: 'group' },
  };
  const groupCreate = {
    ...createItem('1', 'planned', { enabled: false }),
    target: groupTarget,
  };
  mockBatch({ items: [item('1', 'planned'), groupCreate], members: [pendingMember('1')] });
  renderBatchPanel({ batchId: 'batch' });
  await screen.findByRole('button', { name: 'Confirm execution' });
  expect(screen.queryByText(/Initial account state policy/)).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Confirm execution' }));
  expect(
    within(screen.getByRole('dialog')).queryByText(/Initial account state policy/),
  ).not.toBeInTheDocument();
});

it('summarizes only current retry attempts and keeps distinct limitations separate', async () => {
  const makeRow = (id: string, externalId: string) => ({
    ...item(id, 'planned'),
    target: {
      kind: 'object' as const,
      ref: { source_id: 'source', resource_type: 'user', external_id: externalId },
    },
  });
  const pastSuccess = {
    ...makeRow('1', 'past-success'),
    attempts: item('1', 'succeeded').attempts,
  };
  const pastUnknown = { ...makeRow('2', 'past-unknown'), attempts: item('2', 'unknown').attempts };
  const first = makeRow('3', 'retry-one');
  const second = makeRow('4', 'retry-two');
  const third = makeRow('5', 'retry-three');
  const withoutLimit = {
    ...ticket('planned'),
    plan: { ...ticket('planned').plan, limitations: [] },
  };
  const secondAttempt = { ...second.attempts[0], ticket: withoutLimit };
  const currentAttempt = { ...third.attempts[0], ticket: withoutLimit };
  const laterAttempt = { ...third.attempts[0], id: 'not-in-round', ticket: ticket('succeeded') };
  mockBatch({
    items: [
      pastSuccess,
      pastUnknown,
      first,
      { ...second, attempts: [secondAttempt] },
      { ...third, attempts: [currentAttempt, laterAttempt] },
    ],
    members: ['3', '4', '5'].map(pendingMember),
    round: { id: 'retry-round', ordinal: 2 },
  });
  renderBatchPanel({ batchId: 'batch' });
  const dialog = within(await openBatchConfirmation());
  expect(dialog.queryByText(/past-success|past-unknown/)).not.toBeInTheDocument();
  expect(dialog.getByText(/1: user · retry-one/)).toBeInTheDocument();
  expect(dialog.getByText(/2: user · retry-two.*retry-three/)).toBeInTheDocument();
  expect(dialog.getByText(/An external writer can change the object between/)).toBeInTheDocument();
  expect(dialog.getByText(/No limitations specified/)).toBeInTheDocument();
});

it('renders safe localized operation failure reasons without exposing unknown backend data', async () => {
  const failed = item('3', 'failed');
  const unknown = item('4', 'failed');
  calls.getResourceBatch.mockResolvedValue({
    ...batch,
    items: [
      {
        ...failed,
        attempts: [
          { ...failed.attempts[0], ticket: { ...ticket('failed'), error: { code: 'timeout' } } },
        ],
      },
      {
        ...unknown,
        attempts: [
          {
            ...unknown.attempts[0],
            ticket: { ...ticket('failed'), error: { code: 'private-backend-detail' } },
          },
        ],
      },
    ],
  });
  renderBatchPanel({ batchId: 'batch' });
  expect(await screen.findByText('The operation timed out.')).toBeInTheDocument();
  expect(screen.queryByText('timeout')).not.toBeInTheDocument();
  expect(screen.getByText('The failure reason is unavailable.')).toBeInTheDocument();
  expect(screen.queryByText('private-backend-detail')).not.toBeInTheDocument();
});

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.setItem('urm.language', 'en');
  calls.getResourceBatch.mockResolvedValue(batch);
  calls.createResourceBatch.mockResolvedValue(batch);
  calls.confirmResourceBatch.mockResolvedValue(batch);
  calls.stopResourceBatch.mockResolvedValue(batch);
  calls.retryResourceBatch.mockResolvedValue(batch);
});

it('restores by GET, renders mixed outcomes and never exposes redacted changes', async () => {
  renderBatchPanel({ batchId: 'batch' });
  expect(await screen.findByText('Admission denied')).toBeInTheDocument();
  expect(screen.getByText('Succeeded: 1')).toBeInTheDocument();
  expect(screen.getByText('Unknown: 1')).toBeInTheDocument();
  expect(screen.getByText('Failed: 1')).toBeInTheDocument();
  expect(screen.queryByText(/SECRET/)).not.toBeInTheDocument();
  expect(calls.getResourceBatch).toHaveBeenCalledWith('directory', 'batch');
  expect(calls.createResourceBatch).not.toHaveBeenCalled();
});

it('plans without confirmation, freezes the request and reuses the key after a lost response', async () => {
  calls.createResourceBatch.mockRejectedValueOnce(new Error('lost')).mockResolvedValueOnce(batch);
  renderBatchPanel({ selection });
  const input = screen.getByLabelText('Concurrency (1–10)');
  fireEvent.change(input, { target: { value: '11' } });
  expect(screen.getByRole('button', { name: 'Plan batch' })).toBeDisabled();
  fireEvent.change(input, { target: { value: '2' } });
  await userEvent.click(screen.getByRole('button', { name: 'Plan batch' }));
  await screen.findByRole('alert');
  expect(input).toBeDisabled();
  await userEvent.click(screen.getByRole('button', { name: 'Plan batch' }));
  await waitFor(() => {
    expect(calls.createResourceBatch).toHaveBeenCalledTimes(2);
  });
  expect(calls.createResourceBatch.mock.calls[0]).toEqual(calls.createResourceBatch.mock.calls[1]);
  expect(calls.confirmResourceBatch).not.toHaveBeenCalled();
});

it('selects identical draft requests independently', async () => {
  const item = selection[0];
  if (!item) throw new Error('Missing selection fixture');
  renderBatchPanel({ selection: [item, structuredClone(item)] });
  const checkboxes = screen.getAllByRole('checkbox');
  expect(checkboxes).toHaveLength(2);
  const first = checkboxes[0];
  if (!first) throw new Error('Missing checkbox');
  await userEvent.click(first);
  expect(checkboxes[0]).not.toBeChecked();
  expect(checkboxes[1]).toBeChecked();
  await userEvent.click(screen.getByRole('button', { name: 'Plan batch' }));
  await waitFor(() => {
    expect(calls.createResourceBatch).toHaveBeenCalledWith(
      'directory',
      expect.objectContaining({ items: [item] }),
    );
  });
});

it('requires confirmation with round revision and disables retry while planned', async () => {
  renderBatchPanel({ batchId: 'batch' });
  await screen.findByText('Admission denied');
  expect(screen.queryByRole('checkbox', { name: /^Plan retry 2 ·/ })).not.toBeInTheDocument();
  expect(screen.queryByRole('checkbox', { name: /^Plan retry 3 ·/ })).not.toBeInTheDocument();
  expect(screen.getByRole('checkbox', { name: /^Plan retry 4 ·/ })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Plan retry' })).toBeDisabled();
  const dialog = await openBatchConfirmation();
  expect(calls.confirmResourceBatch).not.toHaveBeenCalled();
  await submitBatchConfirmation(dialog);
});

it('prepares a replacement for an unadmitted planned attempt denied by conflict', async () => {
  const failed = item('3', 'planned');
  mockBatch({
    items: [failed],
    members: [deniedMember('3', 'conflict')],
    round: { state: 'stopped' },
  });
  const prepareRetry = vi.fn().mockResolvedValue({ replacement_operation_id: 'replacement' });
  renderBatchPanel({ batchId: 'batch', prepareRetry });
  await planRetry();
  await waitFor(() => {
    expect(calls.retryResourceBatch).toHaveBeenCalledWith(
      'directory',
      'batch',
      expect.objectContaining({
        revision: 2,
        items: [{ item_id: '3', replacement_operation_id: 'replacement' }],
      }),
    );
  });
  expect(prepareRetry).toHaveBeenCalledWith(failed);
});

it('does not reuse a conflict-denied plan without a fresh check', async () => {
  mockBatch({
    items: [item('3', 'planned')],
    members: [deniedMember('3', 'conflict')],
    round: { state: 'stopped' },
  });
  renderBatchPanel({ batchId: 'batch' });
  expect(
    await screen.findByText('A fresh operation check is required to retry.'),
  ).toBeInTheDocument();
  expect(screen.getByRole('checkbox', { name: /^Plan retry 4 ·/ })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Plan retry' })).toBeDisabled();
  expect(calls.retryResourceBatch).not.toHaveBeenCalled();
});

it('reuses a planned attempt denied only by permission after access is restored', async () => {
  mockBatch({
    items: [item('3', 'planned')],
    members: [deniedMember('3', 'permission_denied')],
    round: { state: 'stopped' },
  });
  renderBatchPanel({ batchId: 'batch' });
  await planRetry();
  await waitFor(() => {
    expect(calls.retryResourceBatch).toHaveBeenCalledWith(
      'directory',
      'batch',
      expect.objectContaining({ items: [{ item_id: '3' }] }),
    );
  });
});

it('does not submit an empty replacement after a conflict', async () => {
  mockBatch({
    items: [item('3', 'planned')],
    members: [deniedMember('3', 'conflict')],
    round: { state: 'stopped' },
  });
  renderBatchPanel({ batchId: 'batch', prepareRetry: vi.fn().mockResolvedValue({}) });
  await planRetry();
  await screen.findByRole('alert');
  expect(calls.retryResourceBatch).not.toHaveBeenCalled();
});

it('reuses latest unadmitted replacement and recovers from definitive conflict after refresh', async () => {
  const replacement = {
    ...item('3', 'planned'),
    attempts: [{ ...item('3', 'failed').attempts[0], id: 'old' }, ...item('3', 'planned').attempts],
  };
  const closed = {
    ...batch,
    items: [replacement],
    rounds: [
      {
        id: 'old-round',
        ordinal: 1,
        state: 'completed',
        members: [{ item_id: '3', attempt_id: 'old', admission: 'admitted', denial_code: null }],
      },
      { ...batch.rounds[0], state: 'stopped' },
    ],
  };
  calls.getResourceBatch
    .mockResolvedValueOnce(closed)
    .mockResolvedValueOnce({ ...closed, revision: 3 });
  calls.retryResourceBatch
    .mockRejectedValueOnce(new ApiError(409, 'conflict'))
    .mockResolvedValueOnce({ ...closed, revision: 4 });
  renderBatchPanel({ batchId: 'batch' });
  await retryAfterRefresh();
  expect(calls.retryResourceBatch.mock.calls[0]?.[2]).toEqual(
    expect.objectContaining({ revision: 2, items: [{ item_id: '3' }] }),
  );
  expect(calls.retryResourceBatch.mock.calls[1]?.[2]).toEqual(
    expect.objectContaining({ revision: 3, items: [{ item_id: '3' }] }),
  );
  expect(
    (calls.retryResourceBatch.mock.calls[0]?.[2] as ResourceBatchRetryInput).idempotency_key,
  ).not.toBe(
    (calls.retryResourceBatch.mock.calls[1]?.[2] as ResourceBatchRetryInput).idempotency_key,
  );
});

it('handles populated selections and isolates frozen requests after source changes', async () => {
  calls.createResourceBatch.mockRejectedValueOnce(new Error('lost'));
  const view = renderRerenderable(panel({ selection: [] }));
  view.rerender(panel({ selection: [person('alice')] }));
  expect(screen.getByRole('checkbox', { name: /alice/ })).toBeChecked();
  await userEvent.click(screen.getByRole('button', { name: 'Plan batch' }));
  await screen.findByRole('alert');
  view.rerender(panel({ selection: [person('bob')] }));
  expect(screen.getByRole('checkbox', { name: /alice/ })).toBeInTheDocument();
  expect(screen.queryByRole('checkbox', { name: /bob/ })).not.toBeInTheDocument();
  view.rerender(panel({ sourceName: 'other', sourceId: 'other', selection: [] }));
  expect(screen.queryByRole('checkbox', { name: /alice/ })).not.toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Plan batch' })).toBeDisabled();
  expect(calls.createResourceBatch).toHaveBeenCalledTimes(1);
});

it('drops local batch identity when the source or controlled batch changes', async () => {
  const view = renderRerenderable(panel({ selection }));
  await userEvent.click(screen.getByRole('button', { name: 'Plan batch' }));
  await screen.findByText('Admission denied');
  view.rerender(panel({ sourceName: 'other', sourceId: 'other', selection: [] }));
  expect(screen.queryByText('Admission denied')).not.toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Plan batch' })).toBeDisabled();
  view.rerender(panel({ batchId: 'different' }));
  await waitFor(() => {
    expect(calls.getResourceBatch).toHaveBeenCalledWith('directory', 'different');
  });
});

it('reuses the frozen retry input after an uncertain failure and refresh', async () => {
  const closed = { ...batch, rounds: [{ ...batch.rounds[0], state: 'stopped' }] };
  calls.getResourceBatch.mockResolvedValue(closed);
  calls.retryResourceBatch.mockRejectedValueOnce(new Error('lost')).mockResolvedValueOnce(closed);
  renderBatchPanel({ batchId: 'batch' });
  await retryAfterRefresh();
  expect(calls.retryResourceBatch.mock.calls[0]).toEqual(calls.retryResourceBatch.mock.calls[1]);
});

it('stops future admissions using the current round revision', async () => {
  mockBatch({ round: { state: 'confirmed' } });
  renderBatchPanel({ batchId: 'batch' });
  await userEvent.click(await screen.findByRole('button', { name: 'Stop admissions' }));
  await waitFor(() => {
    expect(calls.stopResourceBatch).toHaveBeenCalledWith('directory', 'batch', {
      revision: 2,
      round_id: 'round',
    });
  });
});

it('refuses a different source instead of silently filtering the selection', () => {
  renderBatchPanel({ sourceId: 'other', selection });
  expect(screen.getByRole('alert')).toHaveTextContent('another source');
  expect(screen.getByRole('button', { name: 'Plan batch' })).toBeDisabled();
  expect(calls.createResourceBatch).not.toHaveBeenCalled();
});

it('blocks resubmitting a rejected create after permission loss', async () => {
  calls.createResourceBatch.mockRejectedValueOnce(new ApiError(403, 'private details'));
  renderBatchPanel({ selection });
  await userEvent.click(screen.getByRole('button', { name: 'Plan batch' }));
  await screen.findByRole('alert');
  expect(screen.getByRole('button', { name: 'Plan batch' })).toBeDisabled();
  expect(screen.queryByText('private details')).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Reset and create a new plan' }));
  expect(screen.getByRole('button', { name: 'Plan batch' })).toBeEnabled();
  expect(calls.createResourceBatch).toHaveBeenCalledTimes(1);
});

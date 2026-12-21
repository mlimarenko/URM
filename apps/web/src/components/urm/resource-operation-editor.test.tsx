import { beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { createApiMock, createRouterMock } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import {
  api,
  ApiError,
  type ResourceObject,
  type ResourceDestination,
  type ResourceOperationSpec,
  type ResourceOperationTicket,
  type ResourceTypeSpec,
  type Source,
} from '@/api';
import { ResourceOperationEditor, SavedResourceOperationView } from './resource-operation-editor';
import { SessionContext, type SessionValue } from '@/hooks/use-session';

vi.mock('@/api', (original) =>
  createApiMock(original, {
    planResourceOperation: vi.fn(),
    executeResourceOperation: vi.fn(),
    getResourceOperation: vi.fn(),
    readResource: vi.fn(),
    createResourceBatch: vi.fn(),
    getResourceBatch: vi.fn(),
    confirmResourceBatch: vi.fn(),
    listSources: vi.fn(),
    listProviders: vi.fn(),
    listSecrets: vi.fn(),
    listRuns: vi
      .fn()
      .mockResolvedValue({ items: [{ id: 'old-run', temporal_run_id: 'temporal-old' }], total: 1 }),
  }),
);
vi.mock('@tanstack/react-router', () => createRouterMock({ pathname: '/sources/example' }));

const source: Source = {
  id: 'source-id',
  name: 'example',
  kind: 'example',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: null,
  created_at: '',
  updated_at: '',
};
const operation: ResourceOperationSpec = {
  name: 'edit',
  action: 'edit',
  target: 'object',
  permission: 'sources.manage',
  effect: 'write',
  idempotency: 'safe',
  guarantee: 'observed_precondition',
  managed_by: 'resource',
  attributes: ['title'],
  expectation_attributes: [],
  secret_attributes: [],
  security_attributes: [],
  destination: 'none',
  destination_effect: 'none',
};
const type: ResourceTypeSpec = {
  name: 'user',
  title: 'User',
  identity_attribute: 'id',
  read: { list: true, get: true, search: true },
  operations: [operation],
  attributes: [
    {
      name: 'title',
      title: 'Title',
      value_type: 'string',
      nullable: true,
      mutable: true,
      visibility: 'public',
      mutation_class: 'ordinary',
    },
  ],
};
const object: ResourceObject = {
  ref: { source_id: source.id, resource_type: 'user', external_id: 'opaque-1' },
  attributes: { title: 'before' },
  redacted_fields: [],
  unavailable_fields: [],
  version: null,
  supported_operations: ['edit'],
  freshness: { origin: 'live', observed_at: '2026-01-01T00:00:00Z', expires_at: null },
};
const deleteOperation: ResourceOperationSpec = {
  name: 'delete',
  action: 'directory.delete_object',
  target: 'object',
  permission: 'sources.manage',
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
const deleteType: ResourceTypeSpec = { ...type, operations: [deleteOperation] };
const deleteObject: ResourceObject = {
  ...object,
  version: 'v1',
  supported_operations: ['delete'],
};

beforeAll(() => {
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.setPointerCapture = () => undefined;
  Element.prototype.releasePointerCapture = () => undefined;
  Element.prototype.scrollIntoView = () => undefined;
});

beforeEach(() => {
  vi.clearAllMocks();
});

function renderTwoSelectedObjects() {
  return renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={type}
      declaredTypes={[type]}
      target={{ kind: 'selection', refs: [object.ref, { ...object.ref, external_id: 'opaque-2' }] }}
      onClose={vi.fn()}
    />,
  );
}

it.each(['unavailable_fields', 'redacted_fields'] as const)(
  'disables an atomic public field marked in %s without posting',
  async (field) => {
    const atomic = { ...operation, guarantee: 'backend_atomic' as const };
    const atomicType = { ...type, operations: [atomic] };
    renderWithProviders(
      <ResourceOperationEditor
        source={source}
        type={atomicType}
        declaredTypes={[atomicType]}
        target={{
          kind: 'object',
          observation: {
            object: { ...object, version: 'v1', [field]: ['title'] },
            observation_id: 'get-id',
          },
        }}
        onClose={vi.fn()}
      />,
    );
    const checkbox = screen.getByRole('checkbox', { name: 'Изменить Title' });
    expect(checkbox).toBeDisabled();
    expect(screen.getByText('Недоступно')).toBeVisible();
    await userEvent.click(checkbox);
    expect(screen.getByRole('button', { name: 'Подготовить план' })).toBeDisabled();
    expect(api.planResourceOperation).not.toHaveBeenCalled();
  },
);

it('submits an available atomic field with its observed version', async () => {
  const atomic = { ...operation, guarantee: 'backend_atomic' as const };
  const atomicType = { ...type, operations: [atomic] };
  vi.mocked(api.planResourceOperation).mockRejectedValue(new Error('test response'));
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={atomicType}
      declaredTypes={[atomicType]}
      target={{
        kind: 'object',
        observation: { object: { ...object, version: 'v1' }, observation_id: 'get-id' },
      }}
      onClose={vi.fn()}
    />,
  );
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.type(screen.getByLabelText('Title'), 'after');
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  const call = vi.mocked(api.planResourceOperation).mock.calls[0];
  expect(call?.[0]).toBe('example');
  expect(call?.[1].observation_id).toBe('get-id');
  expect(call?.[1].request).toMatchObject({
    values: { title: 'after' },
    preconditions: { version: 'v1', expectations: {} },
  });
});

it('allows clearing a selected field that becomes unavailable without posting it', async () => {
  const atomic = { ...operation, guarantee: 'backend_atomic' as const };
  const atomicType = { ...type, operations: [atomic] };
  let refresh: (() => void) | undefined;
  function RefreshObservation() {
    const [unavailable, setUnavailable] = useState(false);
    refresh = () => {
      setUnavailable(true);
    };
    return (
      <ResourceOperationEditor
        source={source}
        type={atomicType}
        declaredTypes={[atomicType]}
        target={{
          kind: 'object',
          observation: {
            object: { ...object, version: 'v1', unavailable_fields: unavailable ? ['title'] : [] },
            observation_id: unavailable ? 'new-get' : 'get-id',
          },
        }}
        onClose={vi.fn()}
      />
    );
  }
  renderWithProviders(<RefreshObservation />);
  const checkbox = screen.getByRole('checkbox', { name: 'Изменить Title' });
  await userEvent.click(checkbox);
  await userEvent.type(screen.getByLabelText('Title'), 'after');
  act(() => {
    if (!refresh) throw new Error('Missing refresh callback');
    refresh();
  });
  expect(checkbox).toBeChecked();
  expect(checkbox).toBeEnabled();
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  expect(api.planResourceOperation).not.toHaveBeenCalled();
  await userEvent.click(checkbox);
  expect(checkbox).not.toBeChecked();
  expect(checkbox).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Подготовить план' })).toBeDisabled();
  expect(api.planResourceOperation).not.toHaveBeenCalled();
});

it('plans the captured object, shows the authoritative diff, and requires confirmation before execute', async () => {
  const saved = vi.fn();
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({
      id: 'op-1',
      source_id: source.id,
      status: 'planned',
      request: input.request,
      plan: {
        guarantee: 'observed_precondition',
        allowed_attributes: ['title'],
        preconditions: input.request.preconditions ?? {},
        serialization: 'urm_object',
        limitations: ['external_writer_race'],
        changes: [{ attribute: 'title', before: 'before', after: 'after', redacted: false }],
        destination: input.request.destination ?? null,
      },
      result: null,
      error: null,
      temporal_run_id: null,
    }),
  );
  vi.mocked(api.executeResourceOperation).mockImplementation(async (name, id) => {
    const input = vi.mocked(api.planResourceOperation).mock.calls[0]?.[1];
    if (!input) throw new Error('Missing plan input');
    const planned = await api.planResourceOperation(name, input);
    return {
      ...planned,
      id,
      status: 'succeeded',
      temporal_run_id: 'temporal-old',
      result: { status: 'applied', resource: null, changed_attributes: ['title'] },
    };
  });
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={type}
      declaredTypes={[type]}
      target={{ kind: 'object', observation: { object, observation_id: 'get-id' } }}
      onClose={vi.fn()}
      onSaved={saved}
    />,
  );
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.type(screen.getByLabelText('Title'), 'after');
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  expect(await screen.findByText(/before → after/)).toBeVisible();
  expect(screen.getByText(/edit \(edit\)/)).toBeVisible();
  expect(screen.getByText('Эффект: write')).toBeVisible();
  expect(screen.queryByText(/Разрушающая операция/)).toBeNull();
  expect(
    within(screen.getByRole('region', { name: 'Цель операции' })).getByText(
      /source-id · user · opaque-1/,
    ),
  ).toBeVisible();
  const planCall = vi.mocked(api.planResourceOperation).mock.calls[0];
  expect(planCall?.[0]).toBe('example');
  expect(planCall?.[1].observation_id).toBe('get-id');
  expect(planCall?.[1].request).toMatchObject({
    target: { kind: 'object', ref: object.ref },
    values: { title: 'after' },
    preconditions: {
      version: null,
      expectations: { title: { kind: 'present', value: 'before' } },
    },
  });
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
  expect(saved).toHaveBeenCalledWith({ kind: 'operation', id: 'op-1' });
  await userEvent.click(screen.getByRole('button', { name: 'Подтвердить выполнение' }));
  const confirm = await screen.findByRole('dialog', { name: 'Подтвердить выполнение' });
  expect(within(confirm).getByText(/source-id · user · opaque-1/)).toBeVisible();
  expect(within(confirm).getByText(/edit \(edit\)/)).toBeVisible();
  expect(within(confirm).queryByText(/Разрушающая операция/)).toBeNull();
  await userEvent.type(within(confirm).getByRole('textbox'), 'выполнить');
  await userEvent.click(within(confirm).getByRole('button', { name: 'Подтвердить выполнение' }));
  await waitFor(() => {
    expect(api.executeResourceOperation).toHaveBeenCalledWith('example', 'op-1');
  });
  expect(await screen.findByText(/applied/)).toBeVisible();
  await waitFor(() => {
    expect(api.listRuns).toHaveBeenCalledWith({
      source_id: source.id,
      temporal_run_id: 'temporal-old',
    });
  });
  expect(
    within(screen.getByRole('region', { name: 'Цель операции' })).getByText(
      /source-id · user · opaque-1/,
    ),
  ).toBeVisible();
});

it('keeps a delete with no changes destructive in the plan and typed confirmation', async () => {
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({
      id: 'op-delete',
      source_id: source.id,
      status: 'planned',
      request: input.request,
      plan: {
        guarantee: 'backend_atomic',
        allowed_attributes: [],
        preconditions: input.request.preconditions ?? {},
        serialization: 'urm_object',
        limitations: [],
        changes: [],
        destination: null,
      },
      result: null,
      error: null,
      temporal_run_id: null,
    }),
  );
  vi.mocked(api.executeResourceOperation).mockImplementation(async (name, id) => {
    const input = vi.mocked(api.planResourceOperation).mock.calls[0]?.[1];
    if (!input) throw new Error('Missing plan input');
    const planned = await api.planResourceOperation(name, input);
    return {
      ...planned,
      id,
      status: 'succeeded',
      result: { status: 'applied', resource: null, changed_attributes: [] },
    };
  });
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={deleteType}
      declaredTypes={[deleteType]}
      target={{
        kind: 'object',
        observation: { object: deleteObject, observation_id: 'get-delete' },
      }}
      onClose={vi.fn()}
    />,
  );
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  expect(await screen.findByText(/delete \(directory\.delete_object\)/)).toBeVisible();
  expect(screen.getByText('Эффект: destructive')).toBeVisible();
  expect(screen.getByRole('alert')).toHaveTextContent(/Разрушающая операция/);
  expect(screen.getAllByText(/source-id · user · opaque-1/).length).toBeGreaterThan(0);
  expect(screen.queryByText(/before → after/)).toBeNull();
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('button', { name: 'Подтвердить выполнение' }));
  const confirm = await screen.findByRole('dialog', {
    name: 'Подтвердить разрушающую операцию',
  });
  expect(within(confirm).getByText(/delete \(directory\.delete_object\)/)).toBeVisible();
  expect(within(confirm).getAllByText(/source-id · user · opaque-1/).length).toBeGreaterThan(0);
  expect(within(confirm).getAllByText(/Разрушающая операция/).length).toBeGreaterThan(0);
  const word = within(confirm).getByRole('textbox');
  const confirmButton = within(confirm).getByRole('button', { name: 'Подтвердить выполнение' });
  expect(confirmButton).toBeDisabled();
  await userEvent.type(word, 'выполнить');
  expect(confirmButton).toBeDisabled();
  await userEvent.clear(word);
  await userEvent.type(word, 'delete');
  expect(confirmButton).toBeEnabled();
  await userEvent.click(confirmButton);
  await waitFor(() => {
    expect(api.executeResourceOperation).toHaveBeenCalledWith('example', 'op-delete');
  });
});

const savedId = '70cf6e4e-408c-49b1-8378-35f4739d22cf';
const savedDestination: ResourceDestination = {
  parent: { source_id: source.id, resource_type: 'group', external_id: 'container-1' },
  name: 'renamed',
};
function savedTicket(
  status: ResourceOperationTicket['status'] = 'unknown',
  destination: ResourceDestination | null = null,
): ResourceOperationTicket {
  return {
    id: savedId,
    source_id: source.id,
    status,
    request: {
      target: { kind: 'object', ref: object.ref },
      operation: 'edit',
      required_guarantee: 'observed_precondition',
      destination,
    },
    plan: {
      guarantee: 'observed_precondition',
      allowed_attributes: [],
      preconditions: {},
      changes: [],
      serialization: 'urm_object',
      limitations: ['external_writer_race'],
      destination,
    },
    error: null,
    result: null,
    temporal_run_id: null,
  };
}
function recovery(kind: 'operation' | 'batch' = 'operation') {
  return (
    <SavedResourceOperationView
      source={source}
      types={[type]}
      saved={{ kind, id: savedId }}
      onClose={vi.fn()}
      onSaved={vi.fn()}
    />
  );
}

it('refreshes a queued ticket to completion without repeating the write', async () => {
  vi.mocked(api.getResourceOperation)
    .mockResolvedValueOnce(savedTicket('queued'))
    .mockResolvedValueOnce(savedTicket('succeeded'));
  renderWithProviders(recovery());
  expect(await screen.findByText('Состояние: queued')).toBeVisible();
  expect(await screen.findByText('Состояние: succeeded', {}, { timeout: 4000 })).toBeVisible();
  expect(api.getResourceOperation).toHaveBeenCalledTimes(2);
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
});

it('recovers unknown and pending operations across a fresh mount without planning, Get or execute', async () => {
  vi.mocked(api.getResourceOperation).mockResolvedValue(savedTicket());
  const view = renderWithProviders(recovery());
  expect(await screen.findByText('Состояние: unknown')).toBeVisible();
  expect(screen.getByText(/Результат неизвестен/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Подтвердить выполнение' })).not.toBeInTheDocument();
  view.unmount();
  vi.mocked(api.getResourceOperation).mockResolvedValue(savedTicket('running'));
  renderWithProviders(recovery());
  expect(await screen.findByText('Состояние: running')).toBeVisible();
  expect(api.getResourceOperation).toHaveBeenCalledTimes(2);
  expect(api.getResourceOperation).toHaveBeenLastCalledWith(source.name, savedId);
  expect(api.planResourceOperation).not.toHaveBeenCalled();
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
  expect(api.readResource).not.toHaveBeenCalled();
});

it.each([403, 404, 409])(
  'recovers an unavailable operation as a dismissible error (%i)',
  async (status) => {
    if (status === 409)
      vi.mocked(api.getResourceOperation).mockResolvedValue({
        ...savedTicket('planned'),
        source_id: 'other-source',
      });
    else
      vi.mocked(api.getResourceOperation).mockRejectedValue(new ApiError(status, 'private detail'));
    renderWithProviders(recovery());
    if (status === 403) expect(await screen.findByText(/Недостаточно прав/)).toBeVisible();
    else expect(await screen.findByRole('alert')).toBeVisible();
    expect(screen.getByRole('button', { name: 'К ресурсам' })).toBeEnabled();
    expect(screen.queryByText('private detail')).not.toBeInTheDocument();
    expect(
      screen.queryByRole('button', { name: 'Подтвердить выполнение' }),
    ).not.toBeInTheDocument();
    expect(api.planResourceOperation).not.toHaveBeenCalled();
    expect(api.executeResourceOperation).not.toHaveBeenCalled();
  },
);

it('does not recover a ticket without source permission', () => {
  renderWithProviders(
    <SessionContext.Provider
      value={{ can: () => false, me: null, query: {} as SessionValue['query'] }}
    >
      {recovery()}
    </SessionContext.Provider>,
  );
  expect(api.getResourceOperation).not.toHaveBeenCalled();
  expect(api.getResourceBatch).not.toHaveBeenCalled();
});

it('reopens the same saved batch without creating or confirming a new batch', async () => {
  vi.mocked(api.getResourceBatch).mockResolvedValue({
    id: savedId,
    source_id: source.id,
    revision: 3,
    concurrency: 1,
    items: [],
    rounds: [],
  });
  const view = renderWithProviders(recovery('batch'));
  await waitFor(() => {
    expect(api.getResourceBatch).toHaveBeenCalledWith(source.name, savedId);
  });
  view.unmount();
  renderWithProviders(recovery('batch'));
  await waitFor(() => {
    expect(api.getResourceBatch).toHaveBeenCalledTimes(2);
  });
  expect(api.createResourceBatch).not.toHaveBeenCalled();
  expect(api.confirmResourceBatch).not.toHaveBeenCalled();
  expect(api.getResourceOperation).not.toHaveBeenCalled();
});

it('plans a reference list as structured immutable refs chosen through the common form', async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const refType: ResourceTypeSpec = {
    ...type,
    operations: [{ ...operation, attributes: ['links'] }],
    attributes: [
      {
        name: 'links',
        title: 'Links',
        value_type: 'reference_list',
        nullable: false,
        mutable: true,
        visibility: 'public',
        mutation_class: 'ordinary',
      },
    ],
  };
  vi.mocked(api.listSources).mockResolvedValue([source]);
  vi.mocked(api.listProviders).mockResolvedValue([
    {
      kind: source.kind,
      package: 'fixture',
      content_digest: 'fixture',
      config_schema: {},
      resources: { version: 1, probe: true, types: [refType] },
    },
  ]);
  vi.mocked(api.readResource).mockResolvedValue({
    id: 'list',
    expires_at: '',
    status: 'succeeded',
    error: null,
    result: { items: [object], next_cursor: null, freshness: object.freshness },
  });
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({ ...savedTicket('planned'), request: input.request }),
  );
  renderWithProviders(
    <QueryClientProvider client={client}>
      <ResourceOperationEditor
        source={source}
        type={refType}
        declaredTypes={[refType]}
        target={{ kind: 'object', observation: { object, observation_id: 'get-id' } }}
        onClose={vi.fn()}
      />
    </QueryClientProvider>,
  );
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Links' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Источник ссылки' }));
  await userEvent.click(await screen.findByRole('option', { name: 'example' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  await waitFor(() => {
    expect(
      client.getQueryState(['resource', 'list', source.id, 'user', '', null])?.fetchStatus,
    ).toBe('idle');
  });
  expect(client.getQueryState(['resource', 'list', source.id, 'user', '', null])?.error).toBeNull();
  await waitFor(() => {
    expect(api.readResource).toHaveBeenCalledWith(
      source.name,
      expect.objectContaining({ kind: 'list', source_id: source.id, resource_type: type.name }),
      expect.any(AbortSignal),
    );
  });
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать opaque-1' }));
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  await waitFor(() => {
    expect(api.planResourceOperation).toHaveBeenCalled();
  });
  const planned = vi.mocked(api.planResourceOperation).mock.calls[0];
  expect(planned?.[0]).toBe(source.name);
  expect(planned?.[1].observation_id).toBe('get-id');
  expect(planned?.[1].request.values).toEqual({ links: [object.ref] });
  expect(planned?.[1].request.preconditions).toEqual({
    version: null,
    expectations: { links: { kind: 'absent' } },
  });
});

it('plans a selected secret as an opaque reference and displays created immutable identity', async () => {
  const fixtureName = 'fixture-vault-entry';
  vi.mocked(api.listSecrets).mockResolvedValue([
    { name: fixtureName, key_version: 1, created_at: '' },
  ]);
  const create: ResourceOperationSpec = {
    ...operation,
    name: 'create',
    target: 'collection',
    effect: 'create',
    guarantee: 'create',
    attributes: ['credential'],
  };
  const createType: ResourceTypeSpec = {
    ...type,
    operations: [create],
    attributes: [
      {
        name: 'credential',
        title: 'Credential',
        value_type: 'string',
        nullable: false,
        mutable: true,
        visibility: 'secret',
        mutation_class: 'protected',
      },
    ],
  };
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({
      id: 'create-id',
      source_id: source.id,
      status: 'planned',
      request: input.request,
      plan: {
        guarantee: 'create',
        allowed_attributes: ['credential'],
        preconditions: {},
        serialization: 'none',
        limitations: [],
        changes: [
          { attribute: 'credential', before: null, after: 'untrusted-value', redacted: false },
        ],
        destination: input.request.destination ?? null,
      },
      result: null,
      error: null,
      temporal_run_id: null,
    }),
  );
  vi.mocked(api.executeResourceOperation).mockImplementation(async () => {
    const input = vi.mocked(api.planResourceOperation).mock.calls[0]?.[1];
    if (!input) throw new Error('Missing plan');
    const planned = await api.planResourceOperation(source.name, input);
    return {
      ...planned,
      status: 'succeeded',
      result: {
        status: 'applied',
        resource: { ...object, ref: { ...object.ref, external_id: 'created-id' } },
        changed_attributes: ['credential'],
      },
    };
  });
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={createType}
      declaredTypes={[createType]}
      target={{ kind: 'collection' }}
      onClose={vi.fn()}
    />,
  );
  expect(
    within(screen.getByRole('region', { name: 'Цель операции' })).getByText('source-id · user'),
  ).toBeVisible();
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Credential' }));
  await userEvent.click(await screen.findByRole('combobox', { name: 'Credential' }));
  await userEvent.click(await screen.findByRole('option', { name: fixtureName }));
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  await waitFor(() => {
    expect(api.planResourceOperation).toHaveBeenCalledTimes(1);
  });
  const submitted = vi.mocked(api.planResourceOperation).mock.calls[0]?.[1];
  expect(submitted?.request.values?.credential).toEqual(`secret://${fixtureName}`);
  expect(screen.queryByText('untrusted-value')).toBeNull();
  await userEvent.click(await screen.findByRole('button', { name: 'Подтвердить выполнение' }));
  const confirm = await screen.findByRole('dialog', { name: 'Подтвердить выполнение' });
  expect(within(confirm).getByText('source-id · user · коллекция')).toBeVisible();
  await userEvent.type(within(confirm).getByRole('textbox'), 'выполнить');
  await userEvent.click(within(confirm).getByRole('button', { name: 'Подтвердить выполнение' }));
  expect(await screen.findByText('source-id · user · created-id')).toBeVisible();
  expect(screen.queryByText('untrusted-value')).toBeNull();
});

it('keeps every refused selected object visible instead of dropping it from a batch', async () => {
  vi.mocked(api.readResource).mockResolvedValue({
    id: 'get',
    status: 'failed',
    expires_at: '',
    result: null,
    error: { code: 'unavailable' },
  });
  renderTwoSelectedObjects();
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.type(screen.getByLabelText('Title'), 'after');
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  expect(await screen.findByText(/opaque-1; пакет не подготовлен/)).toBeVisible();
  expect(screen.getByText(/opaque-2; пакет не подготовлен/)).toBeVisible();
  expect(api.createResourceBatch).not.toHaveBeenCalled();
});

it('passes every selected immutable ref and observation to the existing batch panel', async () => {
  vi.mocked(api.readResource).mockImplementation((_name, request) => {
    if (request.kind !== 'get') throw new Error('Expected get');
    return Promise.resolve({
      id: `get-${request.ref.external_id}`,
      status: 'succeeded',
      expires_at: '',
      result: { ...object, ref: request.ref },
      error: null,
    });
  });
  renderTwoSelectedObjects();
  const targetInfo = screen.getByRole('region', { name: 'Цель операции' });
  expect(within(targetInfo).getByText('Выбрано целей: 2')).toBeVisible();
  expect(within(targetInfo).getByText('source-id · user · opaque-1')).toBeVisible();
  expect(within(targetInfo).getByText('source-id · user · opaque-2')).toBeVisible();
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.type(screen.getByLabelText('Title'), 'after');
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  expect(await screen.findByRole('checkbox', { name: /opaque-1.*edit/ })).toBeChecked();
  expect(screen.getByRole('checkbox', { name: /opaque-2.*edit/ })).toBeChecked();
  expect(api.readResource).toHaveBeenCalledTimes(2);
  vi.mocked(api.createResourceBatch).mockResolvedValue({
    id: 'batch',
    source_id: source.id,
    revision: 1,
    concurrency: 1,
    items: [],
    rounds: [],
  });
  const buttons = screen.getAllByRole('button', { name: 'Подготовить план' });
  const batchButton = buttons.find((button) => !button.hasAttribute('disabled'));
  if (!batchButton) throw new Error('Batch plan button missing');
  await userEvent.click(batchButton);
  await waitFor(() => {
    expect(api.createResourceBatch).toHaveBeenCalledTimes(1);
  });
  const sent = vi.mocked(api.createResourceBatch).mock.calls[0]?.[1];
  expect(sent?.items).toHaveLength(2);
  expect(
    sent?.items.map((item) =>
      item.kind === 'request'
        ? {
            ref: item.request.target.ref,
            values: item.request.values,
            observation: item.observation_id,
          }
        : null,
    ),
  ).toEqual([
    { ref: object.ref, values: { title: 'after' }, observation: 'get-opaque-1' },
    {
      ref: { ...object.ref, external_id: 'opaque-2' },
      values: { title: 'after' },
      observation: 'get-opaque-2',
    },
  ]);
});

it('composes, edits and removes separate collection drafts before one batch plan', async () => {
  const create: ResourceOperationSpec = {
    ...operation,
    name: 'create',
    target: 'collection',
    effect: 'create',
    guarantee: 'create',
  };
  const createType = { ...type, operations: [create] };
  vi.mocked(api.createResourceBatch).mockResolvedValue({
    id: 'batch',
    source_id: source.id,
    revision: 1,
    concurrency: 1,
    items: [],
    rounds: [],
  });
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={createType}
      declaredTypes={[createType]}
      target={{ kind: 'collection-batch' }}
      onClose={vi.fn()}
    />,
  );
  expect(screen.getByRole('button', { name: 'Подготовить план' })).toBeDisabled();
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.click(screen.getByRole('button', { name: 'Добавить в список' }));
  expect(screen.getByRole('alert')).toBeVisible();
  await userEvent.type(screen.getByLabelText('Title'), 'first');
  await userEvent.click(screen.getByRole('button', { name: 'Добавить в список' }));
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.type(screen.getByLabelText('Title'), 'second');
  await userEvent.click(screen.getByRole('button', { name: 'Добавить в список' }));
  await userEvent.click(screen.getByRole('button', { name: 'Изменить элемент 1' }));
  await userEvent.clear(screen.getByLabelText('Title'));
  await userEvent.type(screen.getByLabelText('Title'), 'revised');
  expect(screen.getByRole('button', { name: 'Подготовить план' })).toBeDisabled();
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить элемент' }));
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.type(screen.getByLabelText('Title'), 'removed');
  await userEvent.click(screen.getByRole('button', { name: 'Добавить в список' }));
  await userEvent.click(screen.getByRole('button', { name: 'Удалить элемент 3' }));
  expect(screen.getByText('Элементов: 2 / 128')).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  expect(api.createResourceBatch).not.toHaveBeenCalled();
  expect(api.confirmResourceBatch).not.toHaveBeenCalled();
  const buttons = screen.getAllByRole('button', { name: 'Подготовить план' });
  const batchButton = buttons.find((button) => !button.hasAttribute('disabled'));
  if (!batchButton) throw new Error('Batch plan button missing');
  await userEvent.click(batchButton);
  await waitFor(() => {
    expect(api.createResourceBatch).toHaveBeenCalledTimes(1);
  });
  const items = vi.mocked(api.createResourceBatch).mock.calls[0]?.[1].items;
  expect(
    items?.map((item) =>
      item.kind === 'request'
        ? {
            target: item.request.target,
            values: item.request.values,
            version: item.request.preconditions?.version,
            observation: item.observation_id,
          }
        : null,
    ),
  ).toEqual([
    {
      target: { kind: 'collection', ref: { source_id: source.id, resource_type: type.name } },
      values: { title: 'revised' },
      version: null,
      observation: null,
    },
    {
      target: { kind: 'collection', ref: { source_id: source.id, resource_type: type.name } },
      values: { title: 'second' },
      version: null,
      observation: null,
    },
  ]);
  expect(api.readResource).not.toHaveBeenCalled();
  expect(api.planResourceOperation).not.toHaveBeenCalled();
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
  expect(api.confirmResourceBatch).not.toHaveBeenCalled();
});

it('limits collection drafts to 128 and permits removal at the limit', () => {
  const create: ResourceOperationSpec = {
    ...operation,
    name: 'create',
    target: 'collection',
    effect: 'create',
    guarantee: 'create',
  };
  const createType = { ...type, operations: [create] };
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={createType}
      declaredTypes={[createType]}
      target={{ kind: 'collection-batch' }}
      onClose={vi.fn()}
    />,
  );
  const addToList = screen.getByRole('button', { name: 'Добавить в список' });
  for (let index = 0; index < 128; index++) fireEvent.click(addToList);
  expect(screen.getByText('Элементов: 128 / 128')).toBeVisible();
  expect(addToList).toBeDisabled();
  fireEvent.click(screen.getByRole('button', { name: 'Удалить элемент 128' }));
  expect(addToList).toBeEnabled();
});

it('keeps secret names editable and converts each reference only once', async () => {
  const create: ResourceOperationSpec = {
    ...operation,
    name: 'create',
    target: 'collection',
    effect: 'create',
    guarantee: 'create',
    attributes: [],
    secret_attributes: ['credential'],
  };
  const createType: ResourceTypeSpec = {
    ...type,
    operations: [create],
    attributes: [
      {
        name: 'credential',
        title: 'Credential',
        value_type: 'string',
        nullable: false,
        mutable: true,
        visibility: 'secret',
        mutation_class: 'protected',
      },
    ],
  };
  vi.mocked(api.listSecrets).mockResolvedValue([
    { name: 'vault-entry', key_version: 1, created_at: '' },
  ]);
  vi.mocked(api.createResourceBatch).mockResolvedValue({
    id: 'batch',
    source_id: source.id,
    revision: 1,
    concurrency: 1,
    items: [],
    rounds: [],
  });
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={createType}
      declaredTypes={[createType]}
      target={{ kind: 'collection-batch' }}
      onClose={vi.fn()}
    />,
  );
  await userEvent.click(screen.getByRole('checkbox', { name: 'Заменить секрет Credential' }));
  await userEvent.click(await screen.findByRole('combobox', { name: 'Credential' }));
  await userEvent.click(await screen.findByRole('option', { name: 'vault-entry' }));
  await userEvent.click(screen.getByRole('button', { name: 'Добавить в список' }));
  await userEvent.click(screen.getByRole('button', { name: 'Изменить элемент 1' }));
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить элемент' }));
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  const batchButton = screen
    .getAllByRole('button', { name: 'Подготовить план' })
    .find((button) => !button.hasAttribute('disabled'));
  if (!batchButton) throw new Error('Batch plan button missing');
  await userEvent.click(batchButton);
  await waitFor(() => {
    expect(api.createResourceBatch).toHaveBeenCalledTimes(1);
  });
  const item = vi.mocked(api.createResourceBatch).mock.calls[0]?.[1].items[0];
  expect(item?.kind === 'request' ? item.request.values : null).toEqual({
    credential: 'secret://vault-entry',
  });
});

it('refuses collection batch composition without operation permission', () => {
  const create: ResourceOperationSpec = {
    ...operation,
    name: 'create',
    target: 'collection',
    effect: 'create',
    guarantee: 'create',
  };
  const createType = { ...type, operations: [create] };
  const session: SessionValue = { me: null, query: {} as SessionValue['query'], can: () => false };
  renderWithProviders(
    <SessionContext.Provider value={session}>
      <ResourceOperationEditor
        source={source}
        type={createType}
        declaredTypes={[createType]}
        target={{ kind: 'collection-batch' }}
        onClose={vi.fn()}
      />
    </SessionContext.Provider>,
    { withSession: false },
  );
  expect(screen.queryByRole('button', { name: 'Добавить в список' })).toBeNull();
  expect(api.createResourceBatch).not.toHaveBeenCalled();
});

it('shows unknown outcome without offering another execute', async () => {
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({
      id: 'op',
      source_id: source.id,
      status: 'planned',
      request: input.request,
      plan: {
        guarantee: 'observed_precondition',
        allowed_attributes: [],
        preconditions: input.request.preconditions ?? {},
        serialization: 'urm_object',
        limitations: [],
        changes: [],
        destination: input.request.destination ?? null,
      },
      result: null,
      error: null,
      temporal_run_id: null,
    }),
  );
  vi.mocked(api.executeResourceOperation).mockImplementation(async (name) => {
    const input = vi.mocked(api.planResourceOperation).mock.calls[0]?.[1];
    if (!input) throw new Error('Missing plan');
    return {
      ...(await api.planResourceOperation(name, input)),
      status: 'unknown',
      error: { code: 'effect_unknown' },
    };
  });
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={type}
      declaredTypes={[type]}
      target={{ kind: 'object', observation: { object, observation_id: 'read' } }}
      onClose={vi.fn()}
    />,
  );
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  await userEvent.type(screen.getByLabelText('Title'), 'after');
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  await userEvent.click(await screen.findByRole('button', { name: 'Подтвердить выполнение' }));
  const confirm = await screen.findByRole('dialog', { name: 'Подтвердить выполнение' });
  await userEvent.type(within(confirm).getByRole('textbox'), 'выполнить');
  await userEvent.click(within(confirm).getByRole('button', { name: 'Подтвердить выполнение' }));
  expect(await screen.findByText(/Результат неизвестен/)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Подтвердить выполнение' })).toBeNull();
});

const accountType: ResourceTypeSpec = {
  ...type,
  read: { list: true, get: true, search: false },
  attributes: [
    ...type.attributes,
    {
      name: 'enabled',
      title: 'Enabled',
      value_type: 'boolean',
      nullable: false,
      mutable: true,
      visibility: 'public',
      mutation_class: 'security',
    },
  ],
};

it('disables an unavailable public security field without posting', () => {
  const state: ResourceOperationSpec = {
    ...operation,
    name: 'state',
    guarantee: 'backend_atomic',
    attributes: [],
    security_attributes: ['enabled'],
  };
  const stateType = { ...accountType, operations: [state] };
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={stateType}
      declaredTypes={[stateType]}
      target={{
        kind: 'object',
        observation: {
          object: {
            ...object,
            version: 'v1',
            supported_operations: ['state'],
            unavailable_fields: ['enabled'],
          },
          observation_id: 'get-id',
        },
      }}
      onClose={vi.fn()}
    />,
  );
  expect(screen.getByRole('checkbox', { name: 'Изменить состояние Enabled' })).toBeDisabled();
  expect(screen.getByText('Недоступно')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Подготовить план' })).toBeDisabled();
  expect(api.planResourceOperation).not.toHaveBeenCalled();
});

it.each([true, false])('plans the change from an observed enabled value of %s', async (enabled) => {
  const state: ResourceOperationSpec = {
    ...operation,
    name: 'state',
    guarantee: 'backend_atomic',
    attributes: [],
    security_attributes: ['enabled'],
  };
  const stateType: ResourceTypeSpec = { ...accountType, operations: [state] };
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({
      ...savedTicket('planned'),
      request: input.request,
      plan: {
        guarantee: 'backend_atomic',
        allowed_attributes: ['enabled'],
        preconditions: { version: 'v1', expectations: {} },
        serialization: 'urm_object',
        limitations: [],
        changes: [{ attribute: 'enabled', before: enabled, after: !enabled, redacted: false }],
        destination: null,
      },
    }),
  );
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={stateType}
      declaredTypes={[stateType]}
      target={{
        kind: 'object',
        observation: {
          object: {
            ...object,
            attributes: { enabled },
            version: 'v1',
            supported_operations: ['state'],
          },
          observation_id: 'get-id',
        },
      }}
      onClose={vi.fn()}
    />,
  );
  expect(screen.queryByRole('checkbox', { name: 'Изменить Enabled' })).toBeNull();
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить состояние Enabled' }));
  const flag = await screen.findByLabelText('Enabled');
  expect(flag).toHaveAttribute('aria-checked', String(enabled));
  await userEvent.click(flag);
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  await waitFor(() => {
    expect(api.planResourceOperation).toHaveBeenCalledTimes(1);
  });
  expect(vi.mocked(api.planResourceOperation).mock.calls[0]?.[1].request.values).toEqual({
    enabled: !enabled,
  });
});

it('never offers a security attribute through the generic attributes channel', () => {
  const spoof: ResourceOperationSpec = {
    ...operation,
    name: 'state',
    guarantee: 'backend_atomic',
    attributes: ['enabled'],
    security_attributes: [],
  };
  const spoofType: ResourceTypeSpec = { ...accountType, operations: [spoof] };
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={spoofType}
      declaredTypes={[spoofType]}
      target={{
        kind: 'object',
        observation: { object: { ...object, version: 'v1' }, observation_id: 'get-id' },
      }}
      onClose={vi.fn()}
    />,
  );
  expect(screen.queryByRole('checkbox', { name: /Enabled/ })).toBeNull();
});

it('freezes a required destination in the plan and confirmation without dropping it', async () => {
  const container = {
    source_id: source.id,
    resource_type: 'group',
    external_id: 'container-1',
  };
  const move: ResourceOperationSpec = {
    ...operation,
    name: 'move',
    guarantee: 'backend_atomic',
    attributes: [],
    expectation_attributes: [],
    destination: 'required',
    destination_effect: 'none',
  };
  const groupType: ResourceTypeSpec = {
    name: 'group',
    title: 'Group',
    identity_attribute: 'id',
    read: { list: true, get: true, search: false },
    operations: [],
    attributes: [],
  };
  const moveType: ResourceTypeSpec = { ...type, operations: [move] };
  vi.mocked(api.readResource).mockImplementation((_name, request) => {
    if (request.kind === 'list')
      return Promise.resolve({
        id: 'list',
        status: 'succeeded',
        expires_at: '',
        error: null,
        result: {
          items: [
            {
              ref: container,
              attributes: { id: 'container-1' },
              version: null,
              redacted_fields: [],
              unavailable_fields: [],
              supported_operations: [],
              freshness: object.freshness,
            },
          ],
          next_cursor: null,
          freshness: object.freshness,
        },
      });
    if (request.kind !== 'get') throw new Error('Expected get or list');
    return Promise.resolve({
      id: 'get-id',
      status: 'succeeded',
      expires_at: '',
      error: null,
      result: { ...object, version: 'v1', supported_operations: ['move'] },
    });
  });
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({
      ...savedTicket('planned'),
      request: input.request,
      plan: {
        guarantee: 'backend_atomic',
        allowed_attributes: [],
        preconditions: input.request.preconditions ?? {},
        serialization: 'urm_object',
        limitations: [],
        changes: [],
        destination: input.request.destination ?? null,
      },
    }),
  );
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={moveType}
      declaredTypes={[moveType, groupType]}
      target={{
        kind: 'object',
        observation: {
          object: { ...object, version: 'v1', supported_operations: ['move'] },
          observation_id: 'get-id',
        },
      }}
      onClose={vi.fn()}
    />,
  );
  expect(api.listSources).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Group' }));
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать container-1' }));
  await userEvent.type(screen.getByLabelText('Локальное имя'), 'renamed');
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  await waitFor(() => {
    expect(api.planResourceOperation).toHaveBeenCalledTimes(1);
  });
  expect(vi.mocked(api.planResourceOperation).mock.calls[0]?.[1].request.destination).toEqual({
    parent: container,
    name: 'renamed',
  });
  const planned = screen.getByRole('region', { name: 'Назначение' });
  expect(within(planned).getByText(/container-1/)).toBeVisible();
  expect(within(planned).getByText(/renamed/)).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: 'Подтвердить выполнение' }));
  const confirm = await screen.findByRole('dialog', { name: 'Подтвердить выполнение' });
  expect(within(confirm).getByText(/container-1/)).toBeVisible();
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
});

it('reopens a saved ticket with its frozen destination and never re-plans or executes', async () => {
  vi.mocked(api.getResourceOperation).mockResolvedValue(savedTicket('planned', savedDestination));
  renderWithProviders(recovery());
  expect(await screen.findByText('Состояние: planned')).toBeVisible();
  const planned = screen.getByRole('region', { name: 'Назначение' });
  expect(within(planned).getByText(/container-1/)).toBeVisible();
  expect(within(planned).getByText(/renamed/)).toBeVisible();
  expect(api.planResourceOperation).not.toHaveBeenCalled();
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
  expect(api.readResource).not.toHaveBeenCalled();
});

it('plans an atomic credential reset as an opaque reference over a redacted observation', async () => {
  const secretName = 'fixture-vault-entry';
  vi.mocked(api.listSecrets).mockResolvedValue([
    { name: secretName, key_version: 1, created_at: '' },
  ]);
  const reset: ResourceOperationSpec = {
    ...operation,
    name: 'reset',
    guarantee: 'backend_atomic',
    attributes: [],
    secret_attributes: ['credential'],
  };
  const resetType: ResourceTypeSpec = {
    ...type,
    operations: [reset],
    attributes: [
      {
        name: 'credential',
        title: 'Credential',
        value_type: 'string',
        nullable: false,
        mutable: true,
        visibility: 'secret',
        mutation_class: 'protected',
      },
    ],
  };
  vi.mocked(api.planResourceOperation).mockImplementation((_name, input) =>
    Promise.resolve({
      ...savedTicket('planned'),
      request: input.request,
      plan: {
        guarantee: 'backend_atomic',
        allowed_attributes: ['credential'],
        preconditions: input.request.preconditions ?? {},
        serialization: 'urm_object',
        limitations: [],
        changes: [{ attribute: 'credential', before: null, after: null, redacted: true }],
        destination: null,
      },
    }),
  );
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={resetType}
      declaredTypes={[resetType]}
      target={{
        kind: 'object',
        observation: {
          object: {
            ...object,
            attributes: { id: 'opaque-1' },
            version: 'v1',
            redacted_fields: ['credential'],
            supported_operations: ['reset'],
          },
          observation_id: 'get-id',
        },
      }}
      onClose={vi.fn()}
    />,
  );
  await userEvent.click(screen.getByRole('checkbox', { name: 'Заменить секрет Credential' }));
  await userEvent.click(await screen.findByRole('combobox', { name: 'Credential' }));
  await userEvent.click(await screen.findByRole('option', { name: secretName }));
  await userEvent.click(screen.getByRole('button', { name: 'Подготовить план' }));
  await waitFor(() => {
    expect(api.planResourceOperation).toHaveBeenCalledTimes(1);
  });
  const planned = vi.mocked(api.planResourceOperation).mock.calls[0]?.[1];
  expect(planned?.request.values).toEqual({ credential: `secret://${secretName}` });
  expect(planned?.request.preconditions).toEqual({ version: 'v1', expectations: {} });
  expect(planned?.request.destination).toBeNull();
  expect(await screen.findByText('credential: Скрыто')).toBeVisible();
  expect(screen.queryByText(/secret:\/\//)).toBeNull();
  expect(api.executeResourceOperation).not.toHaveBeenCalled();
});

it('keeps the plan disabled until a declared writable value is supplied', async () => {
  renderWithProviders(
    <ResourceOperationEditor
      source={source}
      type={type}
      declaredTypes={[type]}
      target={{ kind: 'object', observation: { object, observation_id: 'get-id' } }}
      onClose={vi.fn()}
    />,
  );
  const plan = screen.getByRole('button', { name: 'Подготовить план' });
  expect(plan).toBeDisabled();
  expect(
    screen.getByText('Выберите хотя бы одно изменяемое поле и заполните его значением.'),
  ).toBeVisible();
  await userEvent.click(screen.getByRole('checkbox', { name: 'Изменить Title' }));
  expect(plan).toBeDisabled();
  await userEvent.type(screen.getByLabelText('Title'), 'after');
  expect(plan).toBeEnabled();
  expect(api.planResourceOperation).not.toHaveBeenCalled();
});

it('withholds credential fields and explains secrets.manage without permission', () => {
  const reset: ResourceOperationSpec = {
    ...operation,
    name: 'reset',
    guarantee: 'backend_atomic',
    attributes: [],
    secret_attributes: ['credential'],
  };
  const resetType: ResourceTypeSpec = {
    ...type,
    operations: [reset],
    attributes: [
      {
        name: 'credential',
        title: 'Credential',
        value_type: 'string',
        nullable: false,
        mutable: true,
        visibility: 'secret',
        mutation_class: 'protected',
      },
    ],
  };
  const session: SessionValue = {
    me: null,
    query: {} as SessionValue['query'],
    can: (permission) => permission !== 'secrets.manage',
  };
  renderWithProviders(
    <SessionContext.Provider value={session}>
      <ResourceOperationEditor
        source={source}
        type={resetType}
        declaredTypes={[resetType]}
        target={{
          kind: 'object',
          observation: {
            object: {
              ...object,
              attributes: { id: 'opaque-1' },
              version: 'v1',
              redacted_fields: ['credential'],
              supported_operations: ['reset'],
            },
            observation_id: 'get-id',
          },
        }}
        onClose={vi.fn()}
      />
    </SessionContext.Provider>,
    { withSession: false },
  );
  expect(screen.queryByRole('checkbox', { name: 'Заменить секрет Credential' })).toBeNull();
  expect(screen.getByText(/secrets.manage/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Подготовить план' })).toBeDisabled();
});

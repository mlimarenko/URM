import { beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createApiMock } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { api, ApiError, type ResourceTypeSpec, type Source } from '@/api';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import { ResourceWorkspace } from './resource-workspace';
import { ResourceGrantsPanel } from './resource-grants';
import {
  destinationGrant,
  targetGrant,
  grantSelector,
  type TargetGrantChoice,
} from './resource-grant-model';

vi.mock('@/api', (original) =>
  createApiMock(original, {
    listResourceGrants: vi.fn(),
    putResourceGrant: vi.fn(),
    deleteResourceGrant: vi.fn(),
    listPrincipalOptions: vi.fn(),
    readResource: vi.fn(),
  }),
);

const source: Source = {
  id: 'source-id',
  name: 'directory',
  kind: 'directory.ldap',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: null,
  created_at: '',
  updated_at: '',
};
const admin = { id: '00000000-0000-4000-8000-000000000001', display_name: 'Администратор URM' };
const editor = { id: '00000000-0000-4000-8000-000000000002', display_name: 'Редактор Каталога' };

const attributes = [
  {
    name: 'title',
    title: 'Title',
    value_type: 'string' as const,
    nullable: false,
    mutable: true,
    visibility: 'public' as const,
    mutation_class: 'ordinary' as const,
  },
  {
    name: 'password',
    title: 'Password',
    value_type: 'string' as const,
    nullable: false,
    mutable: true,
    visibility: 'secret' as const,
    mutation_class: 'protected' as const,
  },
  {
    name: 'enabled',
    title: 'Enabled',
    value_type: 'boolean' as const,
    nullable: false,
    mutable: true,
    visibility: 'public' as const,
    mutation_class: 'security' as const,
  },
];

const userType: ResourceTypeSpec = {
  name: 'user',
  title: 'User',
  identity_attribute: 'id',
  read: { list: true, get: true, search: true },
  attributes,
  operations: [
    {
      name: 'update',
      action: 'fixture.update',
      permission: 'sources.manage',
      target: 'object',
      effect: 'write',
      idempotency: 'safe',
      guarantee: 'observed_precondition',
      managed_by: 'resource',
      attributes: ['title', 'password', 'enabled'],
      expectation_attributes: [],
      secret_attributes: ['password'],
      security_attributes: ['enabled'],
      destination: 'none',
      destination_effect: 'none',
    },
    {
      name: 'move',
      action: 'fixture.move',
      permission: 'sources.manage',
      target: 'object',
      effect: 'write',
      idempotency: 'provider_key',
      guarantee: 'backend_atomic',
      managed_by: 'resource',
      attributes: [],
      expectation_attributes: [],
      secret_attributes: [],
      security_attributes: [],
      destination: 'required',
      destination_effect: 'none',
    },
  ],
};
const groupType: ResourceTypeSpec = {
  name: 'group',
  title: 'Group',
  identity_attribute: 'id',
  read: { list: true, get: true, search: false },
  attributes: [],
  operations: [],
};
const types = [userType, groupType];
const targetChoice: TargetGrantChoice = {
  resource_type: 'user',
  operation: 'update',
  target: 'object',
  attributes: ['title', 'password', 'enabled'],
  reference: false,
};
const target = targetGrant(admin.id, targetChoice, 'object', ['user-1'], ['title']);
const destination = destinationGrant(
  admin.id,
  { resource_type: 'user', operation: 'move', containers: ['user', 'group'] },
  'group',
  ['group-1'],
);

const freshness = {
  origin: 'live' as const,
  observed_at: '2026-11-01T00:00:00Z',
  expires_at: null,
};
const readTicket = (type: string, externalId: string) => {
  const ids = type === 'user' ? [externalId, 'user-2'] : [externalId];
  return {
    id: `read-${type}`,
    status: 'succeeded' as const,
    expires_at: '',
    error: null,
    result: {
      items: ids.map((id) => ({
        ref: { source_id: source.id, resource_type: type, external_id: id },
        attributes: {},
        redacted_fields: [],
        unavailable_fields: [],
        supported_operations: [],
        version: null,
        freshness,
      })),
      next_cursor: null,
      freshness,
    },
  };
};

beforeAll(() => {
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.setPointerCapture = () => undefined;
  Element.prototype.releasePointerCapture = () => undefined;
  Element.prototype.scrollIntoView = () => undefined;
});

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.listPrincipalOptions).mockImplementation((query) => {
    const all = [admin, editor];
    const ids = query.ids?.split(',') ?? null;
    const items = ids
      ? all.filter((item) => ids.includes(item.id))
      : all.filter(
          (item) =>
            !query.search || item.display_name.toLowerCase().includes(query.search.toLowerCase()),
        );
    return Promise.resolve({ items, total: items.length });
  });
  vi.mocked(api.listResourceGrants).mockResolvedValue([]);
  vi.mocked(api.readResource).mockImplementation((_name, request) => {
    if (request.kind !== 'list') throw new Error('Expected list');
    return Promise.resolve(
      readTicket(request.resource_type, request.resource_type === 'group' ? 'group-1' : 'user-1'),
    );
  });
});

function limitedSession(): SessionValue {
  return {
    me: null,
    query: {} as SessionValue['query'],
    can: (permission) => permission !== 'settings.manage',
  };
}

it('shows grant administration only with settings.manage on the source page', async () => {
  renderWithProviders(<ResourceWorkspace source={source} types={types} />);
  expect(screen.getByRole('button', { name: 'Доступы к операциям' })).toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Доступы к операциям' }));
  expect(await screen.findByText('Правил пока нет')).toBeInTheDocument();
  expect(api.listResourceGrants).toHaveBeenCalledWith('directory', expect.any(AbortSignal));
});

it('hides the grant entrypoint without settings.manage', () => {
  renderWithProviders(
    <SessionContext.Provider value={limitedSession()}>
      <ResourceWorkspace source={source} types={types} />
    </SessionContext.Provider>,
    { withSession: false },
  );
  expect(screen.queryByRole('button', { name: 'Доступы к операциям' })).toBeNull();
  expect(api.listResourceGrants).not.toHaveBeenCalled();
});

it('creates a target grant from immutable selected refs and refetches', async () => {
  renderWithProviders(<ResourceGrantsPanel source={source} types={types} />);
  await userEvent.click(screen.getByRole('button', { name: 'Выдать доступ' }));
  const input = screen.getByRole('combobox', { name: 'Кому' });
  const option = await screen.findByRole('option', { name: admin.display_name });
  await userEvent.click(input);
  await userEvent.keyboard('{ArrowDown}');
  expect(input).toHaveAttribute('aria-activedescendant', option.id);
  expect(option).toHaveAttribute('aria-selected', 'true');
  await userEvent.keyboard('{Escape}');
  expect(input).toHaveFocus();
  expect(input).toHaveAttribute('aria-expanded', 'false');
  expect(input).not.toHaveAttribute('aria-activedescendant');
  await userEvent.keyboard('{ArrowDown}{Enter}');
  expect(screen.getByText(/Достигнут лимит выбора/)).toBeInTheDocument();
  expect(screen.queryByRole('option', { name: editor.display_name })).toBeNull();
  await userEvent.click(await screen.findByRole('button', { name: `Убрать ${admin.display_name}` }));
  await userEvent.click(await screen.findByRole('option', { name: admin.display_name }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  expect(screen.queryByText('Для выбранного типа нет доступных операций.')).toBeNull();
  await userEvent.click(screen.getByRole('combobox', { name: 'Операция' }));
  await userEvent.click(await screen.findByRole('option', { name: 'update · объект' }));
  const [, referenceType] = screen.getAllByRole('combobox', { name: 'Тип ресурса' });
  if (!referenceType) throw new Error('reference type select missing');
  await userEvent.click(referenceType);
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать user-1' }));
  await userEvent.click(screen.getByRole('checkbox', { name: 'title' }));
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(api.putResourceGrant).toHaveBeenCalledWith('directory', {
      principal_id: admin.id,
      resource_type: 'user',
      operation: 'update',
      target: 'object',
      scope: 'target',
      container_type: '',
      external_ids: ['user-1'],
      attributes: ['title'],
    });
  });
  await waitFor(() => {
    expect(api.listResourceGrants).toHaveBeenCalledTimes(2);
  });
});

it('requires an explicit choice for all future referenced accounts', async () => {
  const update = userType.operations[0];
  if (!update) throw new Error('update fixture missing');
  const accessGroup: ResourceTypeSpec = {
    ...groupType,
    operations: [
      {
        ...update,
        name: 'grant',
        action: 'access.grant',
        permission: 'access.manage',
        target: 'object',
        effect: 'access',
        guarantee: 'access_owner',
        managed_by: 'access',
        attributes: [],
        expectation_attributes: [],
        secret_attributes: [],
        security_attributes: [],
        destination: 'none',
      },
    ],
  };
  const object = targetGrant(
    admin.id,
    {
      resource_type: 'user',
      operation: 'access.grant',
      target: 'object',
      attributes: [],
      reference: true,
    },
    'object',
    ['user-1'],
    [],
  );
  let stored = [object];
  vi.mocked(api.listResourceGrants).mockImplementation(() => Promise.resolve(stored));
  vi.mocked(api.putResourceGrant).mockImplementation((_source, grant) => {
    stored = [object, grant];
    return Promise.resolve();
  });
  vi.mocked(api.deleteResourceGrant).mockImplementation(() => {
    stored = [object];
    return Promise.resolve();
  });
  renderWithProviders(<ResourceGrantsPanel source={source} types={[userType, accessGroup]} />);
  await userEvent.click(screen.getByRole('button', { name: 'Выдать доступ' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Администратор URM' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Операция' }));
  await userEvent.click(await screen.findByRole('option', { name: 'access.grant · объект' }));
  expect(screen.getByRole('combobox', { name: 'Область учетных записей' })).toHaveTextContent(
    'Выбранные учетные записи',
  );
  expect(screen.getByRole('button', { name: 'Сохранить' })).toBeDisabled();
  expect(screen.getByText(/отдельное правило с точным идентификатором группы/)).toBeVisible();
  const [, referenceType] = screen.getAllByRole('combobox', { name: 'Тип ресурса' });
  if (!referenceType) throw new Error('reference type select missing');
  await userEvent.click(referenceType);
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать user-1' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Область учетных записей' }));
  await userEvent.click(
    await screen.findByRole('option', {
      name: 'Все существующие и будущие учетные записи этого типа в источнике',
    }),
  );
  await userEvent.click(screen.getByRole('combobox', { name: 'Область учетных записей' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Выбранные учетные записи' }));
  expect(screen.getByRole('button', { name: 'Сохранить' })).toBeDisabled();
  await userEvent.click(screen.getByRole('combobox', { name: 'Область учетных записей' }));
  await userEvent.click(
    await screen.findByRole('option', {
      name: 'Все существующие и будущие учетные записи этого типа в источнике',
    }),
  );
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(api.putResourceGrant).toHaveBeenCalledWith('directory', {
      principal_id: admin.id,
      resource_type: 'user',
      operation: 'access.grant',
      target: 'collection',
      scope: 'target',
      container_type: '',
      external_ids: [],
      attributes: [],
    });
  });
  const broad = 'Все существующие и будущие учетные записи этого типа в источнике';
  const collectionRow = (await screen.findByText(broad)).closest('tr');
  if (!collectionRow) throw new Error('collection row missing');
  expect(screen.getByText('user-1')).toBeVisible();
  await userEvent.click(within(collectionRow).getByRole('button', { name: 'Изменить' }));
  expect(screen.getByText('Источник: directory; тип: User; действие: access.grant.')).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(api.putResourceGrant).toHaveBeenCalledTimes(2);
    expect(api.putResourceGrant).toHaveBeenNthCalledWith(2, 'directory', {
      principal_id: admin.id,
      resource_type: 'user',
      operation: 'access.grant',
      target: 'collection',
      scope: 'target',
      container_type: '',
      external_ids: [],
      attributes: [],
    });
  });
  const reopened = (await screen.findByText(broad)).closest('tr');
  if (!reopened) throw new Error('collection row missing after edit');
  await userEvent.click(within(reopened).getByRole('button', { name: 'Отозвать' }));
  const confirm = await screen.findByRole('dialog', { name: 'Отозвать' });
  await userEvent.type(within(confirm).getByRole('textbox'), 'отозвать');
  await userEvent.click(within(confirm).getByRole('button', { name: 'Отозвать' }));
  await waitFor(() => {
    expect(api.deleteResourceGrant).toHaveBeenCalledWith('directory', {
      principal_id: admin.id,
      resource_type: 'user',
      operation: 'access.grant',
      target: 'collection',
      scope: 'target',
      container_type: '',
    });
  });
  await waitFor(() => {
    expect(screen.queryByText(broad)).toBeNull();
  });
  expect(screen.getByText('user-1')).toBeVisible();
});

it('creates a destination grant with an empty attribute set', async () => {
  renderWithProviders(<ResourceGrantsPanel source={source} types={types} />);
  await userEvent.click(screen.getByRole('button', { name: 'Выдать доступ' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Администратор URM' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Область правила' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Назначение' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Операция' }));
  await userEvent.click(await screen.findByRole('option', { name: 'move' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип контейнера' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Group' }));
  const [, referenceType] = screen.getAllByRole('combobox', { name: 'Тип ресурса' });
  if (!referenceType) throw new Error('reference type select missing');
  await userEvent.click(referenceType);
  await userEvent.click(await screen.findByRole('option', { name: 'Group' }));
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать group-1' }));
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(api.putResourceGrant).toHaveBeenCalledWith('directory', {
      principal_id: admin.id,
      resource_type: 'user',
      operation: 'move',
      target: 'object',
      scope: 'destination',
      container_type: 'group',
      external_ids: ['group-1'],
      attributes: [],
    });
  });
});

it('edits only the payload of an existing key', async () => {
  vi.mocked(api.listResourceGrants).mockResolvedValue([target]);
  renderWithProviders(<ResourceGrantsPanel source={source} types={types} />);
  expect(await screen.findByText('Администратор URM')).toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Изменить' }));
  expect(screen.getByText('Ключ правила')).toBeInTheDocument();
  // The header cell carries the same label, so ask for the editor input itself.
  expect(screen.queryByRole('textbox', { name: 'Кому' })).toBeNull();
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать user-2' }));
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(api.putResourceGrant).toHaveBeenCalledWith(
      'directory',
      expect.objectContaining({
        principal_id: admin.id,
        resource_type: 'user',
        operation: 'update',
        scope: 'target',
        container_type: '',
        external_ids: ['user-1', 'user-2'],
      }),
    );
  });
});

it('keeps the exact key in the delete selector and sends nothing on cancel', async () => {
  vi.mocked(api.listResourceGrants).mockResolvedValue([destination]);
  vi.mocked(api.deleteResourceGrant).mockResolvedValue(undefined);
  renderWithProviders(<ResourceGrantsPanel source={source} types={types} />);
  await userEvent.click(await screen.findByRole('button', { name: 'Отозвать' }));
  const dialog = await screen.findByRole('dialog', { name: 'Отозвать' });
  await userEvent.click(within(dialog).getByRole('button', { name: 'Отмена' }));
  expect(api.deleteResourceGrant).not.toHaveBeenCalled();

  await userEvent.click(screen.getByRole('button', { name: 'Отозвать' }));
  const confirm = await screen.findByRole('dialog', { name: 'Отозвать' });
  await userEvent.type(within(confirm).getByRole('textbox'), 'отозвать');
  await userEvent.click(within(confirm).getByRole('button', { name: 'Отозвать' }));
  await waitFor(() => {
    expect(api.deleteResourceGrant).toHaveBeenCalledWith('directory', grantSelector(destination));
  });
  expect(api.deleteResourceGrant).toHaveBeenCalledWith('directory', {
    principal_id: admin.id,
    resource_type: 'user',
    operation: 'move',
    target: 'object',
    scope: 'destination',
    container_type: 'group',
  });
});

it('shows a forbidden list as permission error, not as an empty result', async () => {
  vi.mocked(api.listResourceGrants).mockRejectedValue(new ApiError(403, 'private'));
  renderWithProviders(<ResourceGrantsPanel source={source} types={types} />);
  expect(await screen.findByText('Недостаточно прав')).toBeInTheDocument();
  expect(screen.queryByText('Правил пока нет')).toBeNull();
});

it('debounces the principal search and hydrates selected names with limit 100', async () => {
  vi.mocked(api.listResourceGrants).mockResolvedValue([target]);
  renderWithProviders(<ResourceGrantsPanel source={source} types={types} />);
  await waitFor(() => {
    expect(api.listPrincipalOptions).toHaveBeenCalledWith(
      { ids: admin.id, limit: 100 },
      expect.any(AbortSignal),
    );
  });
  await userEvent.click(screen.getByRole('button', { name: 'Выдать доступ' }));
  const search = screen.getByRole('combobox', { name: 'Кому' });
  await userEvent.type(search, 'Редактор');
  await waitFor(() => {
    expect(api.listPrincipalOptions).toHaveBeenCalledWith(
      { search: 'Редактор', limit: 50 },
      expect.any(AbortSignal),
    );
  });
});

it('shows the empty-operation notice only for a type without eligible choices', async () => {
  renderWithProviders(<ResourceGrantsPanel source={source} types={[userType, groupType]} />);
  await userEvent.click(screen.getByRole('button', { name: 'Выдать доступ' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Group' }));
  expect(screen.getByText('Для выбранного типа нет доступных операций.')).toBeVisible();
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'User' }));
  expect(screen.queryByText('Для выбранного типа нет доступных операций.')).toBeNull();
});

it('does not offer or accept a raw pseudo grant for a collection', () => {
  const create: TargetGrantChoice = {
    ...targetChoice,
    operation: 'create',
    target: 'collection',
    attributes: ['title'],
  };
  const collection = targetGrant(admin.id, create, 'collection', [], []);
  expect(collection.target).toBe('collection');
  expect(collection.external_ids).toEqual([]);
  expect(() => targetGrant(admin.id, create, 'collection', ['user-1'], [])).toThrow(
    'invalid_request',
  );
});

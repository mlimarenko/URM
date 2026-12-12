import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createApiMock } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { api, type ResourceTypeSpec, type Source } from '@/api';
import { ResourceWorkspace } from './resource-workspace';

vi.mock('@/api', (original) => createApiMock(original, { readResource: vi.fn() }));
vi.mock('./process-launch-picker', () => ({
  ProcessLaunchPicker: ({ context }: { context: { observation_id: string } }) => (
    <div>Captured observation: {context.observation_id}</div>
  ),
}));

const source: Source = {
  id: 'source-1',
  name: 'example',
  kind: 'example',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: null,
  created_at: '',
  updated_at: '',
};
const type: ResourceTypeSpec = {
  name: 'user',
  title: 'Users',
  identity_attribute: 'id',
  read: { list: true, get: true, search: true },
  operations: [],
  attributes: [
    {
      name: 'name',
      title: 'Name',
      value_type: 'string',
      mutation_class: 'ordinary',
      mutable: false,
      nullable: false,
      visibility: 'public',
    },
    {
      name: 'password',
      title: 'Password',
      value_type: 'string',
      mutation_class: 'protected',
      mutable: false,
      nullable: false,
      visibility: 'secret',
    },
    {
      name: 'description',
      title: 'Description',
      value_type: 'string',
      mutation_class: 'ordinary',
      mutable: false,
      nullable: true,
      visibility: 'public',
    },
    {
      name: 'private',
      title: 'Private',
      value_type: 'string',
      mutation_class: 'ordinary',
      mutable: false,
      nullable: true,
      visibility: 'public',
    },
  ],
};
const freshness = {
  origin: 'live' as const,
  observed_at: '2026-01-01T00:00:00Z',
  expires_at: null,
};
const ref = { source_id: source.id, resource_type: type.name, external_id: 'user-1' };
const object = {
  ref,
  attributes: { name: 'Alice', password: 'NEVER SHOW', description: 'ALSO HIDDEN' },
  redacted_fields: ['private'],
  unavailable_fields: ['description'],
  version: null,
  freshness,
  supported_operations: [],
};

beforeAll(() => {
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.setPointerCapture = () => undefined;
  Element.prototype.releasePointerCapture = () => undefined;
  Element.prototype.scrollIntoView = () => undefined;
});

describe('resource workspace', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.readResource).mockImplementation((_name, request) =>
      Promise.resolve({
        id: 'ticket',
        status: 'succeeded',
        expires_at: '',
        error: null,
        result:
          request.kind === 'get'
            ? object
            : {
                items: [object],
                next_cursor: request.kind === 'list' && request.cursor ? null : 'page:2',
                freshness,
              },
      }),
    );
  });

  it('offers collection batch creation without selecting existing objects', async () => {
    const create = {
      name: 'create',
      action: 'create',
      permission: 'sources.manage',
      target: 'collection' as const,
      effect: 'create' as const,
      idempotency: 'safe' as const,
      guarantee: 'create' as const,
      managed_by: 'resource' as const,
      attributes: ['name'],
      expectation_attributes: [],
      secret_attributes: [],
      security_attributes: [],
      destination: 'none' as const,
      destination_effect: 'none' as const,
    };
    renderWithProviders(
      <ResourceWorkspace source={source} types={[{ ...type, operations: [create] }]} />,
    );
    expect(await screen.findByRole('button', { name: 'Создать несколько' })).toBeEnabled();
  });

  it('opens the shared operation editor from selected resource refs', async () => {
    const edit = {
      name: 'edit',
      action: 'edit',
      permission: 'sources.manage',
      target: 'object' as const,
      effect: 'write' as const,
      idempotency: 'safe' as const,
      guarantee: 'observed_precondition' as const,
      managed_by: 'resource' as const,
      attributes: ['name'],
      expectation_attributes: [],
      secret_attributes: [],
      security_attributes: [],
      destination: 'none' as const,
      destination_effect: 'none' as const,
    };
    renderWithProviders(
      <ResourceWorkspace source={source} types={[{ ...type, operations: [edit] }]} />,
    );
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать user-1' }));
    await userEvent.click(screen.getByRole('button', { name: 'Операция для выбранных' }));
    expect(await screen.findByRole('dialog', { name: 'Операция' })).toBeVisible();
  });

  it('keeps the open launcher observation immutable when detail refreshes', async () => {
    let readCount = 0;
    vi.mocked(api.readResource).mockImplementation((_name, request) =>
      Promise.resolve({
        id: request.kind === 'get' ? `get-${String(++readCount)}` : 'list',
        status: 'succeeded',
        expires_at: '',
        error: null,
        result: request.kind === 'get' ? object : { items: [object], next_cursor: null, freshness },
      }),
    );
    renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    await userEvent.click(await screen.findByRole('button', { name: 'user-1' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Запустить процесс' }));
    expect(screen.getByText('Captured observation: get-1')).toBeVisible();
    const refresh = screen.getAllByRole('button', { name: 'Обновить' });
    if (!refresh[1]) throw new Error('Detail refresh missing');
    await userEvent.click(refresh[1]);
    await waitFor(() => {
      expect(readCount).toBe(2);
    });
    expect(screen.getByText('Captured observation: get-1')).toBeVisible();
  });

  it('reads selected immutable identity and hides secret and unavailable values', async () => {
    renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать user-1' }));
    expect(screen.getByText('Выбрано: 1')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'user-1' }));
    await waitFor(() => {
      expect(screen.getAllByText('Alice')).toHaveLength(2);
    });
    expect(screen.queryByText('NEVER SHOW')).toBeNull();
    expect(screen.queryByText('ALSO HIDDEN')).toBeNull();
    expect(api.readResource).toHaveBeenCalledWith(
      'example',
      { kind: 'get', ref },
      expect.any(AbortSignal),
    );
    await userEvent.click(screen.getByRole('button', { name: 'Снять выбор' }));
    expect(screen.getByText('Выбрано: 0')).toBeVisible();
  });

  it('uses cursor history and resets it for a submitted search', async () => {
    renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Вперёд' }));
    await waitFor(() => {
      expect(api.readResource).toHaveBeenCalledWith(
        'example',
        expect.objectContaining({ kind: 'list', cursor: 'page:2' }),
        expect.any(AbortSignal),
      );
    });
    await userEvent.type(screen.getByRole('textbox', { name: 'Поиск ресурсов' }), 'alice');
    await userEvent.click(screen.getByRole('button', { name: 'Поиск ресурсов' }));
    await waitFor(() => {
      expect(api.readResource).toHaveBeenCalledWith(
        'example',
        expect.objectContaining({ kind: 'list', query: 'alice', cursor: null }),
        expect.any(AbortSignal),
      );
    });
    expect(screen.getByRole('button', { name: 'Назад' })).toBeDisabled();
  });

  it('keeps provider paging as the only navigation on the cursor collection', async () => {
    renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    const table = await screen.findByRole('group', { name: 'Users' });
    expect(await within(table).findByText('Alice')).toBeVisible();
    // Provider pages are not a complete local collection: no column filters, no invented totals.
    expect(within(table).queryByRole('searchbox')).toBeNull();
    expect(within(table).queryByRole('combobox')).toBeNull();
    const pages = screen.getByRole('navigation', { name: 'Страницы списка' });
    expect(within(pages).getByText('стр. 1')).toBeVisible();
    expect(pages).not.toHaveTextContent('из');
  });

  it('shows permission denial separately from an empty list', async () => {
    vi.mocked(api.readResource).mockResolvedValue({
      id: 'ticket',
      status: 'failed',
      expires_at: '',
      error: { code: 'permission_denied' },
      result: null,
    });
    renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    expect(await screen.findByText('Недостаточно прав')).toBeVisible();
    expect(screen.queryByText('Ресурсы не найдены')).toBeNull();
  });

  it('shows ordered public row attributes while suppressing redacted, unavailable and secret values', async () => {
    vi.mocked(api.readResource).mockResolvedValue({
      id: 'ticket',
      status: 'succeeded',
      expires_at: '',
      error: null,
      result: {
        items: [{ ...object, attributes: { ...object.attributes, private: 'HIDDEN REDACTED' } }],
        next_cursor: null,
        freshness,
      },
    });
    renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    expect(await screen.findByText('Alice')).toBeVisible();
    expect(screen.getByRole('columnheader', { name: 'Name' })).toBeVisible();
    expect(screen.queryByText('HIDDEN REDACTED')).toBeNull();
    expect(screen.queryByText('ALSO HIDDEN')).toBeNull();
    expect(screen.queryByText('NEVER SHOW')).toBeNull();
  });

  it('distinguishes unsupported failed tickets from an empty successful list without retrying', async () => {
    vi.mocked(api.readResource).mockResolvedValue({
      id: 'ticket',
      status: 'failed',
      expires_at: '',
      error: { code: 'unsupported' },
      result: null,
    });
    renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    expect(await screen.findByText('Чтение этого ресурса не поддерживается.')).toBeVisible();
    expect(screen.queryByText('Ресурсы не найдены')).toBeNull();
    expect(api.readResource).toHaveBeenCalledTimes(1);
  });

  it('clears selection, active object, search and cursor on type and source changes', async () => {
    const group = { ...type, name: 'group', title: 'Groups' };
    vi.mocked(api.readResource).mockImplementation((_name, request) =>
      Promise.resolve({
        id: 'ticket',
        status: 'succeeded',
        expires_at: '',
        error: null,
        result:
          request.kind === 'get'
            ? object
            : {
                items:
                  request.kind === 'list'
                    ? [
                        {
                          ...object,
                          ref: {
                            ...ref,
                            source_id: request.source_id,
                            resource_type: request.resource_type,
                          },
                        },
                      ]
                    : [],
                next_cursor: 'page:2',
                freshness,
              },
      }),
    );
    function SourceSwitch() {
      const [current, setCurrent] = useState(source);
      return (
        <>
          <button
            onClick={() => {
              setCurrent({ ...source, id: 'source-2', name: 'other' });
            }}
          >
            Switch source
          </button>
          <ResourceWorkspace source={current} types={[type, group]} />
        </>
      );
    }
    renderWithProviders(<SourceSwitch />);
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать user-1' }));
    await userEvent.click(screen.getByRole('button', { name: 'user-1' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вперёд' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
    await userEvent.click(await screen.findByRole('option', { name: 'Groups' }));
    expect(await screen.findByText('Выбрано: 0')).toBeVisible();
    expect(screen.getByText('Выберите ресурс')).toBeVisible();
    await waitFor(() => {
      expect(api.readResource).toHaveBeenCalledWith(
        'example',
        expect.objectContaining({
          kind: 'list',
          resource_type: 'group',
          cursor: null,
          query: null,
        }),
        expect.any(AbortSignal),
      );
    });
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать user-1' }));
    await userEvent.click(screen.getByRole('button', { name: 'Switch source' }));
    expect(await screen.findByText('Выбрано: 0')).toBeVisible();
    await waitFor(() => {
      expect(api.readResource).toHaveBeenCalledWith(
        'other',
        expect.objectContaining({
          kind: 'list',
          source_id: 'source-2',
          resource_type: 'user',
          cursor: null,
          query: null,
        }),
        expect.any(AbortSignal),
      );
    });
  });

  it('shows loading, then an empty result, without inventing a total', async () => {
    let resolveRead!: (value: Awaited<ReturnType<typeof api.readResource>>) => void;
    vi.mocked(api.readResource).mockReturnValue(
      new Promise((resolve) => {
        resolveRead = resolve;
      }),
    );
    const { container } = renderWithProviders(<ResourceWorkspace source={source} types={[type]} />);
    expect(container.querySelector('[aria-busy="true"]')).toBeInTheDocument();
    resolveRead({
      id: 'ticket',
      status: 'succeeded',
      expires_at: '',
      error: null,
      result: { items: [], next_cursor: null, freshness },
    });
    expect(await screen.findByText('Ресурсы не найдены')).toBeVisible();
  });

  it('does not send list or search requests for unsupported capabilities', () => {
    renderWithProviders(
      <ResourceWorkspace
        source={source}
        types={[{ ...type, read: { list: false, search: false, get: false } }]}
      />,
    );
    expect(screen.getByText('Ресурсы не поддерживаются')).toBeVisible();
    expect(screen.queryByRole('textbox', { name: 'Поиск ресурсов' })).toBeNull();
    expect(api.readResource).not.toHaveBeenCalled();
  });
});

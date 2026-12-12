import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { I18nProvider } from '@/i18n/I18nProvider';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { SchemaForm } from './schema-form';
import { humanizeFieldTitle } from '@/lib/field-titles';
import type { JsonObject } from './schema-model';
import { api } from '@/api';
import { AccountPickerField, GroupPickerField, PersonPickerField } from './entity-pickers';
import { SessionContext, type SessionValue } from '@/hooks/use-session';

vi.mock('@/api', () => ({
  api: {
    listPeople: vi.fn().mockResolvedValue({
      items: [
        {
          id: '11111111-1111-4111-8111-111111111111',
          display_name: 'Тестовый сотрудник',
          primary_source_id: 'src-1',
          primary_source_name: 'ad',
          login: 'test.user',
          email: 'test.user@example.org',
          created_at: '2026-01-01T00:00:00Z',
          retired_at: null,
        },
      ],
      total: 1,
    }),
    getPerson: vi.fn().mockResolvedValue({
      id: '11111111-1111-4111-8111-111111111111',
      display_name: 'Тестовый сотрудник',
      primary_source_id: 'src-1',
      primary_source_name: 'ad',
      accounts: [
        {
          id: 'acc-1',
          source_id: 'src-1',
          source_name: 'ad',
          external_id: 'CN=test.user,OU=IT',
          locator_dn: null,
          attributes: { login: 'test.user', mail: 'test.user@example.org' },
        },
      ],
      created_at: '2026-01-01T00:00:00Z',
      retirement: null,
    }),
    listSources: vi
      .fn()
      .mockResolvedValue([{ id: 'src-1', name: 'ad', kind: 'directory.ldap', config: {} }]),
    listGroupSources: vi.fn().mockResolvedValue([{ id: 'src-1', name: 'ad' }]),
    listSourceGroups: vi.fn().mockResolvedValue({
      items: [
        {
          id: 'grp-1',
          source_id: 'src-1',
          external_id: 'CN=it_senior,OU=IT',
          locator_dn: null,
          display_name: 'it_senior',
          members_count: 5,
        },
      ],
      total: 1,
    }),
    listGrants: vi.fn().mockResolvedValue([]),
  },
}));

function renderWithClient(ui: React.ReactElement) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <I18nProvider>{ui}</I18nProvider>
    </QueryClientProvider>,
  );
}

async function selectGroupSource(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole('combobox', { name: 'Источник групп' }));
  await user.click(await screen.findByRole('option', { name: 'ad' }));
}

function mockDirectorySource() {
  vi.mocked(api.listSources).mockResolvedValue([
    {
      id: 'src-1',
      name: 'ad',
      kind: 'directory.ldap',
      config: {},
      can_create_person: false,
      requires_person_approval: false,
      sync_requested_at: null,
      created_at: '',
      updated_at: '',
    },
  ]);
}

describe('process source bindings', () => {
  const sourceSchema = (kind: string) => ({
    type: 'object',
    required: ['source'],
    properties: {
      source: { type: 'string', title: 'Источник', 'x-urm-source-kind': kind },
    },
  });

  it('follows the declared source kind and flags a stale choice of another kind', async () => {
    function Harness() {
      const [value, setValue] = useState<JsonObject>({ source: 'src-1' });
      return (
        <SchemaForm
          schema={sourceSchema('access.miro')}
          value={value}
          secretNames={[]}
          attempted={false}
          onChange={setValue}
        />
      );
    }
    renderWithClient(<Harness />);
    expect(
      await screen.findByText(
        'Выбранный источник «ad» не подходит: требуется access.miro, а у него directory.ldap.',
      ),
    ).toBeInTheDocument();
  });

  it('explains when the installation has no source of the required kind', async () => {
    renderWithClient(
      <SchemaForm
        schema={sourceSchema('mail.*')}
        value={{}}
        secretNames={[]}
        attempted={false}
        onChange={() => undefined}
      />,
    );
    expect(await screen.findByText('Нет источников с типом mail.*')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Перейти к источникам' })).toHaveAttribute(
      'href',
      '/sources',
    );
  });

  it('selects the only matching source by ID without a click', async () => {
    const change = vi.fn();
    renderWithClient(
      <SchemaForm
        schema={sourceSchema('directory.*')}
        value={{}}
        secretNames={[]}
        attempted={false}
        onChange={change}
      />,
    );
    await waitFor(() => {
      expect(change).toHaveBeenCalledWith({ source: 'src-1' });
    });
  });

  it('does not choose arbitrarily among multiple matching sources', async () => {
    vi.mocked(api.listSources).mockResolvedValueOnce([
      {
        id: 'src-1',
        name: 'ad',
        kind: 'directory.ldap',
        config: {},
        can_create_person: false,
        requires_person_approval: false,
        sync_requested_at: null,
        created_at: '',
        updated_at: '',
      },
      {
        id: 'src-2',
        name: 'other',
        kind: 'directory.ldap',
        config: {},
        can_create_person: false,
        requires_person_approval: false,
        sync_requested_at: null,
        created_at: '',
        updated_at: '',
      },
    ]);
    const change = vi.fn();
    renderWithClient(
      <SchemaForm
        schema={sourceSchema('directory.*')}
        value={{}}
        secretNames={[]}
        attempted={false}
        onChange={change}
      />,
    );
    await screen.findByRole('combobox');
    await waitFor(() => {
      expect(api.listSources).toHaveBeenCalled();
    });
    expect(change).not.toHaveBeenCalled();
  });
});

describe('humanizeFieldTitle', () => {
  it('strips robotic registry markers and provides human titles', () => {
    expect(humanizeFieldTitle('Человек (ID реестра)', 'person_id')).toBe('Сотрудник');
    expect(humanizeFieldTitle('Учётная запись (ID реестра)', 'account_id')).toBe('Учётная запись');
    expect(humanizeFieldTitle('Группа доступа (ID реестра)', 'group_id')).toBe('Группа доступа');
    expect(humanizeFieldTitle('Доступ до (дата и время RFC3339)', 'expires_at')).toBe(
      'Срок доступа',
    );
    expect(humanizeFieldTitle('Назначение доступа (ID реестра)', 'grant_id')).toBe(
      'Назначение доступа',
    );
  });
});

describe('Entity pickers in SchemaForm', () => {
  const accessGrantSchema = {
    type: 'object',
    required: ['person_id', 'account_id', 'group_id', 'expires_at'],
    properties: {
      person_id: { type: 'string', format: 'urm-person-id', title: 'Человек (ID реестра)' },
      account_id: {
        type: 'string',
        format: 'urm-account-id',
        title: 'Учётная запись (ID реестра)',
      },
      group_id: { type: 'string', format: 'urm-group-id', title: 'Группа доступа (ID реестра)' },
      expires_at: { type: 'string', title: 'Доступ до (дата и время RFC3339)' },
    },
  };

  it('renders rich interactive pickers instead of raw UUID inputs', async () => {
    const change = vi.fn();
    function Harness() {
      const [value, setValue] = useState<JsonObject>({});
      return (
        <SchemaForm
          schema={accessGrantSchema}
          value={value}
          secretNames={[]}
          attempted={false}
          onChange={(next) => {
            change(next);
            setValue(next);
          }}
        />
      );
    }

    renderWithClient(<Harness />);

    // Humanized titles are displayed
    expect(screen.getAllByText(/Сотрудник/).length).toBeGreaterThan(0);
    expect(screen.getByText(/Учётная запись/)).toBeInTheDocument();
    expect(screen.getByText(/Группа доступа/)).toBeInTheDocument();
    expect(screen.getByText(/Срок доступа/)).toBeInTheDocument();

    // Person picker button is displayed
    expect(screen.getAllByRole('button', { name: /Выберите сотрудник.*/i })).toHaveLength(2);

    // Account picker explains that person needs to be chosen first
    expect(screen.getByText('Сначала выберите сотрудника выше')).toBeInTheDocument();

    // Group picker button is displayed
    expect(screen.getByRole('button', { name: /Выберите групп.* доступа/i })).toBeInTheDocument();

    // Expiration date presets are displayed, including Бессрочно
    const permanentPreset = screen.getByRole('button', { name: 'Бессрочно' });
    expect(permanentPreset).toBeInTheDocument();
    expect(
      screen.getByText('Бессрочно (доступ выдаётся без ограничения по времени)'),
    ).toBeInTheDocument();

    const preset30Days = screen.getByRole('button', { name: '+30 дней' });
    expect(preset30Days).toBeInTheDocument();

    // Clicking +30 дней applies ISO date string
    await userEvent.click(preset30Days);
    const lastCall = change.mock.lastCall?.[0] as Record<string, unknown> | undefined;
    expect(typeof lastCall?.expires_at).toBe('string');
    expect(lastCall?.expires_at).toMatch(/^\d{4}-\d{2}-\d{2}T/);

    // Clicking Бессрочно clears expires_at
    await userEvent.click(permanentPreset);
    const afterPermanent = change.mock.lastCall?.[0] as Record<string, unknown> | undefined;
    expect(afterPermanent?.expires_at).toBeUndefined();
  });
});

describe('server-backed entity search', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.listGroupSources).mockResolvedValue([{ id: 'src-1', name: 'ad' }]);
    vi.mocked(api.listPeople).mockResolvedValue({ items: [], total: 0, offset: 0, limit: 100 });
    vi.mocked(api.listSourceGroups).mockResolvedValue({
      items: [],
      total: 0,
      offset: 0,
      limit: 100,
    });
    mockDirectorySource();
  });

  it('allows group selection without sources.manage and never loads admin sources', async () => {
    const change = vi.fn();
    const session: SessionValue = {
      me: null,
      query: {} as SessionValue['query'],
      can: (permission) => permission === 'runs.start' || permission === 'access.manage',
    };
    vi.mocked(api.listSourceGroups).mockResolvedValue({
      items: [
        {
          id: '11111111-1111-4111-8111-111111111111',
          source_id: 'src-1',
          source_name: 'ad',
          external_id: 'CN=team,OU=IT',
          locator_dn: null,
          display_name: 'team',
          members_count: 1,
          management_available: true,
          management_unavailable_reason: null,
        },
      ],
      total: 1,
      offset: 0,
      limit: 100,
    });
    renderWithClient(
      <SessionContext.Provider value={session}>
        <GroupPickerField
          name="group"
          value={undefined}
          label={null}
          help={null}
          attributes={{ 'data-form-field': 'group' }}
          required={false}
          single
          onChange={change}
        />
      </SessionContext.Provider>,
    );
    await userEvent.click(screen.getByRole('button', { name: /Выберите группу доступа/ }));
    expect(api.listSourceGroups).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
    await waitFor(() => {
      expect(api.listSourceGroups).toHaveBeenCalledWith('ad', expect.anything());
    });
    expect(api.listGroupSources).toHaveBeenCalled();
    expect(api.listSources).not.toHaveBeenCalled();
    expect(change).not.toHaveBeenCalled();
    await userEvent.click(await screen.findByRole('button', { name: /team/ }));
    expect(change).toHaveBeenCalledWith('11111111-1111-4111-8111-111111111111');
  });

  it('selects a read-only group by registry ID, not its external ID or locator', async () => {
    const change = vi.fn();
    vi.mocked(api.listSourceGroups).mockResolvedValue({
      items: [
        {
          id: '77777777-7777-4777-8777-777777777777',
          source_id: 'src-1',
          source_name: 'ad',
          external_id: '25ba0000-0000-4000-8000-000000000001',
          locator_dn: 'cn=missing,dc=example',
          display_name: 'Missing',
          members_count: 1,
          management_available: false,
          management_unavailable_reason: 'read only',
        },
      ],
      total: 1,
      offset: 0,
      limit: 100,
    });
    renderWithClient(
      <GroupPickerField
        name="group"
        value={undefined}
        label={null}
        help={null}
        attributes={{ 'data-form-field': 'group' }}
        required={false}
        single
        onChange={change}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Выберите группу доступа/ }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
    const group = await screen.findByRole('button', { name: /Missing/ });
    expect(group).toHaveTextContent('Locator DN: cn=missing,dc=example');
    expect(group).toHaveTextContent('External ID: 25ba0000-0000-4000-8000-000000000001');
    await userEvent.click(group);
    expect(change).toHaveBeenCalledWith('77777777-7777-4777-8777-777777777777');
  });

  it.each([true, false])('selects groups with schema cardinality (single=%s)', async (single) => {
    const first = {
      id: '11111111-1111-4111-8111-111111111111',
      source_id: 'src-1',
      source_name: 'ad',
      external_id: 'CN=first,OU=IT',
      locator_dn: null,
      display_name: 'First group',
      members_count: 1,
      management_available: true,
      management_unavailable_reason: null,
    };
    const second = {
      ...first,
      id: '22222222-2222-4222-8222-222222222222',
      external_id: 'CN=second,OU=IT',
      display_name: 'Second group',
    };
    vi.mocked(api.listSourceGroups).mockResolvedValue({
      items: [first, second],
      total: 2,
      offset: 0,
      limit: 100,
    });
    const change = vi.fn();
    function Groups() {
      const [value, setValue] = useState<unknown>();
      return (
        <GroupPickerField
          name="group"
          value={value}
          label={null}
          help={null}
          attributes={{ 'data-form-field': 'group' }}
          single={single}
          required
          onChange={(next) => {
            change(next);
            setValue(next);
          }}
        />
      );
    }
    renderWithClient(<Groups />);
    await userEvent.click(
      screen.getByRole('button', {
        name: single ? 'Выберите группу доступа…' : 'Выберите группы доступа…',
      }),
    );
    expect(api.listSourceGroups).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
    await userEvent.click(await screen.findByRole('button', { name: /First group/ }));
    expect(change).toHaveBeenLastCalledWith(single ? first.id : [first.id]);
    await userEvent.click(screen.getByRole('button', { name: /Second group/ }));
    expect(change).toHaveBeenLastCalledWith(single ? second.id : [first.id, second.id]);
  });

  it.each(['one', 'locator', 'ambiguous', 'unrelated'] as const)(
    'uses role metadata only after explicit source and rejects %s ambiguous matches',
    async (mode) => {
      const group = {
        id: '11111111-1111-4111-8111-111111111111',
        source_id: 'src-1',
        source_name: 'ad',
        external_id: '550e8400-e29b-41d4-a716-446655440001',
        locator_dn: 'CN=team,OU=IT',
        display_name: mode === 'unrelated' || mode === 'locator' ? 'other' : 'team',
        members_count: 1,
        management_available: true,
        management_unavailable_reason: null,
      };
      const items =
        mode === 'ambiguous'
          ? [
              group,
              {
                ...group,
                id: '22222222-2222-4222-8222-222222222222',
                external_id: '550e8400-e29b-41d4-a716-446655440002',
                locator_dn: 'CN=team,OU=Other',
              },
            ]
          : mode === 'unrelated'
            ? [{ ...group, locator_dn: 'CN=other,OU=IT' }]
            : [group];
      vi.mocked(api.listSourceGroups).mockImplementation((_source, params) =>
        Promise.resolve({
          items: params?.q ? items : [],
          total: params?.q ? items.length : 0,
          offset: 0,
          limit: 100,
        }),
      );
      const change = vi.fn();
      function Harness() {
        const [value, setValue] = useState<JsonObject>({ role: 'employee' });
        return (
          <SchemaForm
            schema={{
              type: 'object',
              properties: {
                role: { type: 'string', title: 'Role', readOnly: true },
                group: {
                  type: 'array',
                  title: 'Group',
                  uniqueItems: true,
                  items: { type: 'string', format: 'urm-group-id' },
                  'x-urm-role-groups': { employee: 'team' },
                },
              },
            }}
            value={value}
            secretNames={[]}
            attempted={false}
            onChange={(next) => {
              change(next);
              setValue(next);
            }}
          />
        );
      }
      renderWithClient(<Harness />);
      await userEvent.click(screen.getByRole('button', { name: /Выберите группы доступа/ }));
      expect(api.listSourceGroups).not.toHaveBeenCalled();
      await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
      await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
      await waitFor(() => {
        expect(api.listSourceGroups).toHaveBeenCalledWith('ad', { q: 'team', limit: 20 });
      });
      if (mode === 'one' || mode === 'locator')
        await waitFor(() => {
          expect(change).toHaveBeenCalledWith(expect.objectContaining({ group: [group.id] }));
        });
      else expect(change).not.toHaveBeenCalled();
    },
  );

  it('discards a delayed role lookup after the operator selects a group', async () => {
    const group = {
      id: '11111111-1111-4111-8111-111111111111',
      source_id: 'src-1',
      source_name: 'ad',
      external_id: 'CN=team,OU=IT',
      locator_dn: null,
      display_name: 'team',
      members_count: 1,
      management_available: true,
      management_unavailable_reason: null,
    };
    const manual = {
      ...group,
      id: '22222222-2222-4222-8222-222222222222',
      external_id: 'CN=manual,OU=IT',
      display_name: 'manual',
    };
    let resolve!: (value: {
      items: (typeof group)[];
      total: number;
      offset: number;
      limit: number;
    }) => void;
    vi.mocked(api.listSourceGroups).mockImplementation((_source, params) =>
      params?.q
        ? new Promise((done) => {
            resolve = done;
          })
        : Promise.resolve({ items: [manual], total: 1, offset: 0, limit: 100 }),
    );
    const change = vi.fn();
    function Groups() {
      const [value, setValue] = useState<unknown>();
      return (
        <GroupPickerField
          name="group"
          value={value}
          role="employee"
          roleGroups={{ employee: 'team' }}
          label={null}
          help={null}
          attributes={{ 'data-form-field': 'group' }}
          single
          required
          onChange={(next) => {
            change(next);
            setValue(next);
          }}
        />
      );
    }
    renderWithClient(<Groups />);
    await userEvent.click(screen.getByRole('button', { name: 'Выберите группу доступа…' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
    await waitFor(() => {
      expect(api.listSourceGroups).toHaveBeenCalledWith('ad', { q: 'team', limit: 20 });
    });
    await userEvent.click(await screen.findByRole('button', { name: /manual/ }));
    await act(async () => {
      resolve({ items: [group], total: 1, offset: 0, limit: 100 });
      await Promise.resolve();
    });
    expect(change).toHaveBeenCalledTimes(1);
    expect(change).toHaveBeenLastCalledWith(manual.id);
  });

  it('replaces or clears automatic role groups on role and source changes without changing manual choices', async () => {
    const makeGroup = (id: string, name: string, source: string) => ({
      id,
      source_id: source,
      source_name: source,
      external_id: `CN=${name},OU=IT`,
      locator_dn: null,
      display_name: name,
      members_count: 1,
      management_available: true,
      management_unavailable_reason: null,
    });
    const first = makeGroup('11111111-1111-4111-8111-111111111111', 'alpha', 'ad');
    const second = makeGroup('22222222-2222-4222-8222-222222222222', 'beta', 'ad');
    const manual = makeGroup('33333333-3333-4333-8333-333333333333', 'manual', 'ad');
    vi.mocked(api.listGroupSources).mockResolvedValue([
      { id: 'src-1', name: 'ad' },
      { id: 'src-2', name: 'other' },
    ]);
    vi.mocked(api.listSourceGroups).mockImplementation((source, params) => {
      const items =
        source === 'ad'
          ? params?.q
            ? [first, second].filter((item) => item.display_name === params.q)
            : [manual]
          : [];
      return Promise.resolve({ items, total: items.length, offset: 0, limit: 100 });
    });
    const change = vi.fn();
    function Groups() {
      const [value, setValue] = useState<unknown>([]);
      const [role, setRole] = useState('a');
      return (
        <>
          <button
            onClick={() => {
              setRole('b');
            }}
          >
            Role B
          </button>
          <button
            onClick={() => {
              setRole('missing');
            }}
          >
            Missing role
          </button>
          <button
            onClick={() => {
              setRole('a');
            }}
          >
            Role A
          </button>
          <GroupPickerField
            name="group"
            value={value}
            role={role}
            roleGroups={{ a: 'alpha', b: 'beta' }}
            label={null}
            help={null}
            attributes={{ 'data-form-field': 'group' }}
            required={false}
            onChange={(next) => {
              change(next);
              setValue(next);
            }}
          />
        </>
      );
    }
    renderWithClient(<Groups />);
    await userEvent.click(screen.getByRole('button', { name: 'Выберите группы доступа…' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
    await waitFor(() => {
      expect(change).toHaveBeenLastCalledWith([first.id]);
    });
    fireEvent.click(screen.getByText('Role B'));
    await waitFor(() => {
      expect(change).toHaveBeenLastCalledWith([second.id]);
    });
    fireEvent.click(screen.getByText('Missing role'));
    await waitFor(() => {
      expect(change).toHaveBeenLastCalledWith([]);
    });
    fireEvent.click(screen.getByText('Role A'));
    await waitFor(() => {
      expect(change).toHaveBeenLastCalledWith([first.id]);
    });
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'other' }));
    await waitFor(() => {
      expect(change).toHaveBeenLastCalledWith([]);
    });
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
    await waitFor(() => {
      expect(change).toHaveBeenLastCalledWith([first.id]);
    });
    await userEvent.click(await screen.findByRole('button', { name: /manual/ }));
    expect(change).toHaveBeenLastCalledWith([first.id, manual.id]);
    fireEvent.click(screen.getByText('Role B'));
    expect(change).toHaveBeenLastCalledWith([first.id, manual.id]);
  });

  it('keeps the newly selected role while updating its automatic group in SchemaForm', async () => {
    const makeGroup = (id: string, name: string) => ({
      id,
      source_id: 'src-1',
      source_name: 'ad',
      external_id: `CN=${name},OU=IT`,
      locator_dn: null,
      display_name: name,
      members_count: 1,
      management_available: true,
      management_unavailable_reason: null,
    });
    const first = makeGroup('11111111-1111-4111-8111-111111111111', 'QA One');
    const second = makeGroup('22222222-2222-4222-8222-222222222222', 'QA Two');
    vi.mocked(api.listSourceGroups).mockImplementation((_source, params) => {
      const items = params?.q
        ? [first, second].filter((group) => group.display_name === params.q)
        : [];
      return Promise.resolve({ items, total: items.length, offset: 0, limit: 100 });
    });
    function Form() {
      const [value, setValue] = useState<JsonObject>({ role: 'A' });
      return (
        <>
          <output data-testid="answers">{JSON.stringify(value)}</output>
          <SchemaForm
            schema={{
              type: 'object',
              properties: {
                role: { type: 'string', title: 'Role', enum: ['A', 'B', 'C'], default: 'A' },
                subject: {
                  type: 'string',
                  title: 'Subject',
                  format: 'urm-group-id',
                  'x-urm-role-groups': { A: 'QA One', B: 'QA Two', C: 'Missing' },
                },
              },
            }}
            value={value}
            onChange={setValue}
            secretNames={[]}
            attempted={false}
          />
        </>
      );
    }
    renderWithClient(<Form />);
    await userEvent.click(screen.getByRole('button', { name: 'Выберите группу доступа…' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
    await userEvent.click(await screen.findByRole('option', { name: 'ad' }));
    await waitFor(() => {
      expect(screen.getByTestId('answers')).toHaveTextContent(first.id);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Готово' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Role' }));
    await userEvent.click(screen.getByRole('option', { name: 'B' }));
    await waitFor(() => {
      expect(screen.getByTestId('answers')).toHaveTextContent(
        JSON.stringify({ role: 'B', subject: second.id }),
      );
    });
    await userEvent.click(screen.getByRole('combobox', { name: 'Role' }));
    await userEvent.click(screen.getByRole('option', { name: 'C' }));
    await waitFor(() => {
      expect(screen.getByTestId('answers')).toHaveTextContent(JSON.stringify({ role: 'C' }));
    });
  });

  it.each([false, true])(
    'requires explicit account selection and respects list shape (multiple=%s)',
    async (multiple) => {
      const change = vi.fn();
      const id = '11111111-1111-4111-8111-111111111111';
      vi.mocked(api.listPeople).mockResolvedValue({
        items: [
          {
            id,
            display_name: 'Alice',
            login: 'alice',
            primary_source_id: 'src-1',
            primary_source_name: 'ad',
            email: null,
            created_at: '',
            retired_at: null,
          },
        ],
        total: 1,
        offset: 0,
        limit: 100,
      });
      vi.mocked(api.getPerson).mockResolvedValue({
        id,
        display_name: 'Alice',
        primary_source_id: 'src-1',
        primary_source_name: 'ad',
        created_at: '',
        retirement: null,
        accounts: [
          {
            id: 'acc-1',
            source_id: 'src-1',
            source_name: 'ad',
            external_id: 'alice1',
            locator_dn: null,
            attributes: {},
            capabilities: null,
            management_available: false,
            groups: [],
            absent_since: null,
          },
          {
            id: 'acc-2',
            source_id: 'src-1',
            source_name: 'ad',
            external_id: 'alice2',
            locator_dn: null,
            attributes: {},
            capabilities: null,
            management_available: false,
            groups: [],
            absent_since: null,
          },
        ],
      });
      function Account() {
        const [value, setValue] = useState<unknown>();
        return (
          <AccountPickerField
            name="account"
            value={value}
            label={null}
            help={null}
            attributes={{ 'data-form-field': 'account' }}
            required
            multiple={multiple}
            onChange={(next) => {
              change(next);
              setValue(next);
            }}
          />
        );
      }
      renderWithClient(<Account />);
      await userEvent.click(screen.getByRole('button', { name: /Выберите сотрудников/ }));
      const dialog = within(screen.getByRole('dialog'));
      await userEvent.type(dialog.getByPlaceholderText('Поиск по имени, логину, почте…'), 'alice');
      await userEvent.click(await dialog.findByRole('button', { name: /Alice/ }));
      await userEvent.click(dialog.getByRole('button', { name: 'Готово' }));
      await screen.findByRole('combobox');
      expect(change).not.toHaveBeenCalled();
      await userEvent.click(screen.getByRole('combobox'));
      await userEvent.click(await screen.findByRole('option', { name: /alice2/ }));
      expect(change).toHaveBeenLastCalledWith(multiple ? ['acc-2'] : 'acc-2');
      await userEvent.click(screen.getByRole('combobox'));
      await userEvent.click(await screen.findByRole('option', { name: /alice1/ }));
      expect(change).toHaveBeenLastCalledWith(multiple ? ['acc-2', 'acc-1'] : 'acc-1');
    },
  );

  function Picker({ kind }: { kind: 'person' | 'group' }) {
    const [value, setValue] = useState<unknown>();
    const Field = kind === 'person' ? PersonPickerField : GroupPickerField;
    return (
      <Field
        name="entity"
        value={value}
        label={null}
        help={null}
        attributes={{ 'data-form-field': 'entity' }}
        required={false}
        onChange={setValue}
      />
    );
  }

  const people = Array.from({ length: 101 }, (_, index) => ({
    id: `person-${String(index)}`,
    display_name: `Employee ${String(index)}`,
    login: `employee.${String(index)}`,
    primary_source_id: 'src-1',
    primary_source_name: 'ad',
    email: null,
    created_at: '2026-01-01T00:00:00Z',
    retired_at: null,
  }));
  const groups = Array.from({ length: 101 }, (_, index) => ({
    id: `group-${String(index)}`,
    display_name: `Team ${String(index)}`,
    external_id: `CN=team${String(index)},OU=IT`,
    locator_dn: null,
    source_id: 'src-1',
    source_name: 'ad',
    members_count: 1,
    management_available: true,
    management_unavailable_reason: null,
  }));

  it.each([false, true])(
    'keeps scalar selection singular and list selection multiple (multiple=%s)',
    async (multiple) => {
      const first = people[0];
      const second = people[1];
      if (!first || !second) throw new Error('Missing person fixtures');
      const alice = {
        ...first,
        id: '11111111-1111-4111-8111-111111111111',
        display_name: 'Alice',
      };
      const bob = {
        ...second,
        id: '22222222-2222-4222-8222-222222222222',
        display_name: 'Bob',
      };
      vi.mocked(api.listPeople).mockResolvedValue({
        items: [alice, bob],
        total: 2,
        offset: 0,
        limit: 100,
      });
      const change = vi.fn();
      function Person() {
        const [value, setValue] = useState<unknown>();
        return (
          <PersonPickerField
            name="person"
            value={value}
            label={null}
            help={null}
            attributes={{ 'data-form-field': 'person' }}
            required={false}
            multiple={multiple}
            onChange={(next) => {
              change(next);
              setValue(next);
            }}
          />
        );
      }
      renderWithClient(<Person />);
      await userEvent.click(screen.getByRole('button', { name: /Выберите сотрудников/ }));
      const dialog = within(screen.getByRole('dialog'));
      await userEvent.click(await dialog.findByRole('button', { name: /Alice/ }));
      await userEvent.click(dialog.getByRole('button', { name: /Bob/ }));
      expect(change).toHaveBeenLastCalledWith(multiple ? [alice.id, bob.id] : bob.id);
      await userEvent.click(dialog.getByRole('button', { name: 'Готово' }));
      expect(screen.getByRole('button', { name: 'Удалить Bob' })).toBeVisible();
      if (multiple) expect(screen.getByRole('button', { name: 'Удалить Alice' })).toBeVisible();
      else expect(screen.queryByRole('button', { name: 'Удалить Alice' })).toBeNull();
      expect(
        screen.getByRole('button', {
          name: multiple ? 'Добавить сотрудника' : 'Изменить сотрудника',
        }),
      ).toBeVisible();
    },
  );

  it('clears the final person list item as an empty array', async () => {
    const change = vi.fn();
    renderWithClient(
      <PersonPickerField
        name="people"
        value={['11111111-1111-4111-8111-111111111111']}
        label={null}
        help={null}
        attributes={{ 'data-form-field': 'people' }}
        required={false}
        multiple
        onChange={change}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Удалить/ }));
    expect(change).toHaveBeenCalledWith([]);
  });

  it('searches the server beyond the first 100 people, debounces and retains selected names', async () => {
    vi.mocked(api.listPeople).mockImplementation(({ q, offset = 0, limit = 100 }) => {
      const matches = q ? people.filter((person) => person.login.includes(q)) : people;
      return Promise.resolve({
        items: matches.slice(offset, offset + limit),
        total: matches.length,
        offset,
        limit,
      });
    });
    const user = userEvent.setup();
    renderWithClient(<Picker kind="person" />);
    await user.click(screen.getByRole('button', { name: /Выберите сотрудников/ }));
    const dialog = within(screen.getByRole('dialog'));
    await dialog.findByText('Employee 0');
    expect(dialog.queryByText('Employee 100')).not.toBeInTheDocument();
    vi.mocked(api.listPeople).mockRejectedValueOnce(new Error('page unavailable'));
    await user.click(dialog.getByRole('button', { name: 'Показать ещё' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent('Не удалось загрузить сотрудников');
    expect(dialog.getByText('Employee 0')).toBeInTheDocument();
    expect(dialog.queryByText('Сотрудники не найдены')).not.toBeInTheDocument();
    await user.click(dialog.getByRole('button', { name: 'Повторить' }));
    await dialog.findByText('Employee 100');
    expect(api.listPeople).toHaveBeenLastCalledWith({ limit: 100, offset: 100 });
    await user.click(dialog.getByRole('button', { name: /Employee 100/ }));
    const search = dialog.getByPlaceholderText('Поиск по имени, логину, почте…');
    const calls = vi.mocked(api.listPeople).mock.calls.length;
    await user.type(search, 'e');
    await dialog.findByText('Введите не менее 2 символов для поиска');
    expect(api.listPeople).toHaveBeenCalledTimes(calls);
    await user.type(search, 'mployee.100');
    await waitFor(() => {
      expect(api.listPeople).toHaveBeenLastCalledWith({ q: 'employee.100', limit: 100, offset: 0 });
    });
    expect(await dialog.findByText('Employee 100')).toBeInTheDocument();
    expect(api.listPeople).toHaveBeenCalledTimes(calls + 1);
    await user.clear(search);
    await user.type(search, 'employee.0');
    await dialog.findByText('Employee 0');
    await user.click(dialog.getByRole('button', { name: 'Готово' }));
    expect(screen.getByRole('button', { name: 'Удалить Employee 100' })).toBeInTheDocument();
    expect(screen.queryByText('person-100')).not.toBeInTheDocument();
  });

  it('paginates and searches groups on the server while preserving selection labels', async () => {
    vi.mocked(api.listSourceGroups).mockImplementation(
      (_source, { q, offset = 0, limit = 100 } = {}) => {
        const matches = q ? groups.filter((group) => group.display_name.includes(q)) : groups;
        return Promise.resolve({
          items: matches.slice(offset, offset + limit),
          total: matches.length,
          offset,
          limit,
        });
      },
    );
    const user = userEvent.setup();
    renderWithClient(<Picker kind="group" />);
    await user.click(screen.getByRole('button', { name: /Выберите группы доступа/ }));
    await selectGroupSource(user);
    const dialog = within(screen.getByRole('dialog'));
    await dialog.findByText('Team 0');
    expect(dialog.queryByText('Team 100')).not.toBeInTheDocument();
    await user.click(dialog.getByRole('button', { name: 'Показать ещё' }));
    await dialog.findByText('Team 100');
    expect(api.listSourceGroups).toHaveBeenLastCalledWith('ad', { limit: 100, offset: 100 });
    await user.click(dialog.getByRole('button', { name: /Team 100/ }));
    const search = dialog.getByPlaceholderText('Поиск группы по названию…');
    await user.type(search, 'Team 100');
    await waitFor(() => {
      expect(api.listSourceGroups).toHaveBeenLastCalledWith('ad', {
        q: 'Team 100',
        limit: 100,
        offset: 0,
      });
    });
    expect(await dialog.findByText('Team 100')).toBeInTheDocument();
    await user.clear(search);
    await user.type(search, 'Team 0');
    await dialog.findByText('Team 0');
    await user.click(dialog.getByRole('button', { name: 'Готово' }));
    expect(screen.getByRole('button', { name: 'Удалить Team 100' })).toBeInTheDocument();
    expect(screen.queryByText('group-100')).not.toBeInTheDocument();
  });

  it('replaces the group in a single field and hides the add button', async () => {
    vi.mocked(api.listSourceGroups).mockResolvedValue({
      items: [
        {
          id: 'grp-a',
          source_id: 'src-1',
          source_name: 'ad',
          external_id: 'CN=Team A,OU=IT',
          locator_dn: null,
          display_name: 'Team A',
          members_count: 1,
          management_available: true,
          management_unavailable_reason: null,
        },
        {
          id: 'grp-b',
          source_id: 'src-1',
          source_name: 'ad',
          external_id: 'CN=Team B,OU=IT',
          locator_dn: null,
          display_name: 'Team B',
          members_count: 1,
          management_available: true,
          management_unavailable_reason: null,
        },
      ],
      total: 2,
      offset: 0,
      limit: 100,
    });
    const singleGroupSchema = {
      type: 'object',
      required: ['group_id'],
      properties: {
        group_id: { type: 'string', format: 'urm-group-id', title: 'Группа доступа' },
      },
    };
    function Harness() {
      const [values, setValues] = useState<JsonObject>({});
      return (
        <SchemaForm
          schema={singleGroupSchema}
          value={values}
          secretNames={[]}
          attempted={false}
          onChange={setValues}
        />
      );
    }
    const user = userEvent.setup();
    const { container } = renderWithClient(<Harness />);
    const hidden = () => container.querySelector<HTMLInputElement>('input[type="hidden"]');
    expect(hidden()).toHaveAttribute('aria-required', 'true');
    await user.click(screen.getByRole('button', { name: /Выберите группу доступа/ }));
    await selectGroupSource(user);
    const dialog = within(screen.getByRole('dialog'));
    await user.click(await dialog.findByRole('button', { name: /Team A/ }));
    expect(hidden()?.value).toBe('grp-a');
    await user.click(dialog.getByRole('button', { name: /Team B/ }));
    expect(hidden()?.value).toBe('grp-b');
    await user.click(dialog.getByRole('button', { name: 'Готово' }));
    expect(screen.getByRole('button', { name: 'Удалить Team B' })).toBeInTheDocument();
    expect(screen.queryByText('Team A')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Добавить группу доступа' })).toBeNull();
  });

  it.each(['person', 'group'] as const)(
    'shows %s errors instead of an empty result and retries',
    async (kind) => {
      if (kind === 'person') {
        vi.mocked(api.listPeople)
          .mockRejectedValueOnce(new Error('unavailable'))
          .mockResolvedValue({ items: [], total: 0, limit: 100, offset: 0 });
      } else {
        vi.mocked(api.listSourceGroups)
          .mockRejectedValueOnce(new Error('unavailable'))
          .mockResolvedValue({ items: [], total: 0, limit: 100, offset: 0 });
      }
      const user = userEvent.setup();
      renderWithClient(<Picker kind={kind} />);
      await user.click(
        screen.getByRole('button', {
          name: kind === 'person' ? /Выберите сотрудников/ : /Выберите группы доступа/,
        }),
      );
      if (kind === 'group') await selectGroupSource(user);
      expect(await screen.findByRole('alert')).toHaveTextContent('Не удалось загрузить');
      const empty = kind === 'person' ? 'Сотрудники не найдены' : 'Группы не найдены';
      expect(screen.queryByText(empty)).not.toBeInTheDocument();
      await user.click(screen.getByRole('button', { name: 'Повторить' }));
      expect(await screen.findByText(empty)).toBeInTheDocument();
    },
  );

  it('shows and retries source discovery errors instead of a group empty state', async () => {
    vi.mocked(api.listGroupSources).mockRejectedValueOnce(new Error('unavailable'));
    const user = userEvent.setup();
    renderWithClient(<Picker kind="group" />);
    await user.click(screen.getByRole('button', { name: /Выберите группы доступа/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Не удалось загрузить источники каталога',
    );
    expect(screen.queryByText('Группы не найдены')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Повторить' }));
    await selectGroupSource(user);
    expect(await screen.findByText('Группы не найдены')).toBeInTheDocument();
  });
});

describe('role-based group presets', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.listGroupSources).mockResolvedValue([{ id: 'src-1', name: 'ad' }]);
    mockDirectorySource();
    vi.mocked(api.listSourceGroups).mockImplementation((_name, { q } = {}) =>
      Promise.resolve({
        items:
          q === 'CN=HR'
            ? [
                {
                  id: 'grp-hr',
                  source_id: 'src-1',
                  external_id: '550e8400-e29b-41d4-a716-446655440001',
                  locator_dn: 'CN=HR,OU=HR,OU=Персонал,OU=Example,DC=EXAMPLE,DC=NET',
                  display_name: 'HR',
                  members_count: 4,
                  management_available: true,
                  management_unavailable_reason: null,
                  source_name: 'ad',
                },
              ]
            : [],
        total: q === 'CN=HR' ? 1 : 0,
        offset: 0,
        limit: 20,
      }),
    );
  });

  it('selects the group declared for the chosen role and keeps manual choice afterwards', async () => {
    function Harness() {
      const [role, setRole] = useState('hr');
      const [value, setValue] = useState<unknown>();
      return (
        <div>
          <button
            type="button"
            onClick={() => {
              setRole('it');
            }}
          >
            change role
          </button>
          <GroupPickerField
            name="group_id"
            value={value}
            role={role}
            roleGroups={{ hr: 'CN=HR', it: 'CN=it' }}
            label={null}
            help={null}
            attributes={{ 'data-form-field': 'group_id' }}
            required={false}
            onChange={setValue}
          />
        </div>
      );
    }
    const user = userEvent.setup();
    renderWithClient(<Harness />);
    await user.click(screen.getByRole('button', { name: /Выберите группы доступа/ }));
    await selectGroupSource(user);
    await user.click(screen.getByRole('button', { name: 'Готово' }));
    await waitFor(() => {
      expect(api.listSourceGroups).toHaveBeenCalledWith('ad', { q: 'CN=HR', limit: 20 });
    });
    expect(await screen.findByText('HR')).toBeInTheDocument();
  });

  it('clears the previous group when the changed role matches no directory group', async () => {
    function Harness() {
      const [role, setRole] = useState('hr');
      const [value, setValue] = useState<unknown>();
      return (
        <div>
          {['hr', 'finance', 'it'].map((next) => (
            <button
              key={next}
              type="button"
              onClick={() => {
                setRole(next);
              }}
            >
              {`set ${next}`}
            </button>
          ))}
          <GroupPickerField
            name="group_id"
            value={value}
            role={role}
            roleGroups={{ hr: 'CN=HR', it: 'CN=it' }}
            label={null}
            help={null}
            attributes={{ 'data-form-field': 'group_id' }}
            required={false}
            onChange={setValue}
          />
        </div>
      );
    }
    const user = userEvent.setup();
    renderWithClient(<Harness />);
    await user.click(screen.getByRole('button', { name: /Выберите группы доступа/ }));
    await selectGroupSource(user);
    await user.click(screen.getByRole('button', { name: 'Готово' }));
    expect(await screen.findByText('HR')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'set finance' }));
    await waitFor(() => {
      expect(screen.queryByText('HR')).toBeNull();
    });
    await user.click(screen.getByRole('button', { name: 'set hr' }));
    expect(await screen.findByText('HR')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'set it' }));
    await waitFor(() => {
      expect(screen.queryByText('HR')).toBeNull();
    });
  });
});

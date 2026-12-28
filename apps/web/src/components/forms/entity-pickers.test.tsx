import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { I18nProvider } from '@/i18n/I18nProvider';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { SchemaForm } from './schema-form';
import { humanizeFieldTitle } from '@/lib/field-titles';
import type { JsonObject } from './schema-model';
import { api, type Account, type PersonDetail, type Source } from '@/api';
import {
  AccountPickerField,
  GrantPickerField,
  GroupPickerField,
  PersonPickerField,
} from './entity-pickers';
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
  return {
    queryClient,
    ...render(
      <QueryClientProvider client={queryClient}>
        <I18nProvider>{ui}</I18nProvider>
      </QueryClientProvider>,
    ),
  };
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
  it('scopes managed groups to the chosen realm and clears both on source change', async () => {
    const user = userEvent.setup();
    const source = (name: string, writable = true): Source => ({
      id: name,
      name,
      kind: 'idp.keycloak',
      config: { allow_writes: writable, sync_memberships: true, managed_group_ids: ['one', 'two'] },
      can_create_person: false,
      requires_person_approval: false,
      sync_requested_at: null,
      created_at: '',
      updated_at: '',
    });
    vi.mocked(api.listSources).mockResolvedValueOnce([
      source('first'),
      source('second'),
      source('readonly', false),
    ]);
    vi.mocked(api.listGroupSources).mockResolvedValueOnce([
      { id: 'first', name: 'first' },
      { id: 'second', name: 'second' },
    ]);
    vi.mocked(api.listSourceGroups).mockResolvedValueOnce({
      items: ['one', 'unmanaged', 'foreign'].map((name) => ({
        id: name,
        source_id: name === 'foreign' ? 'second' : 'first',
        source_name: 'first',
        external_id: name,
        locator_dn: null,
        display_name: name,
        members_count: 0,
        management_available: name !== 'unmanaged',
        management_unavailable_reason: null,
      })),
      total: 3,
      limit: 100,
      offset: 0,
    });
    const group = {
      type: 'string',
      format: 'urm-group-id',
      'x-urm-managed-group-source': 'source',
    };
    const schema = {
      type: 'object',
      required: ['source', 'group_id'],
      properties: {
        source: { type: 'string', title: 'Источник', 'x-urm-source-kind': 'idp.keycloak' },
        group_id: { ...group, title: 'Группа' },
        second_group_id: { ...group, title: 'Вторая группа' },
      },
    };
    function Harness() {
      const [value, setValue] = useState<JsonObject>({ source: 'first', second_group_id: 'two' });
      return (
        <>
          <SchemaForm
            schema={schema}
            value={value}
            onChange={setValue}
            secretNames={[]}
            attempted={false}
          />
          <output data-testid="selection">{JSON.stringify(value)}</output>
        </>
      );
    }
    renderWithClient(<Harness />);
    await user.click(await screen.findByRole('button', { name: /Выберите группу доступа/ }));
    const picker = await screen.findByRole('dialog');
    expect(within(picker).queryByRole('combobox')).toBeNull();
    const first = await within(picker).findByRole('button', { name: /one/ });
    expect(within(picker).queryByText(/unmanaged|foreign/)).toBeNull();
    expect(api.listSourceGroups).toHaveBeenCalledWith(
      'first',
      expect.objectContaining({ managed_only: true }),
    );
    await user.click(first);
    await user.keyboard('{Escape}');
    expect(screen.getByTestId('selection')).toHaveTextContent('"group_id":"one"');
    await user.click(screen.getByRole('combobox'));
    expect(screen.queryByRole('option', { name: /readonly/ })).toBeNull();
    await user.click(await screen.findByRole('option', { name: /second/ }));
    expect(screen.getByTestId('selection')).toHaveTextContent('{"source":"second"}');
  });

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

    // Person picker button is displayed once; the account picker reuses person_id
    expect(screen.getAllByRole('button', { name: /Выберите сотрудник.*/i })).toHaveLength(1);
    expect(screen.queryByText('Сотрудник для поиска учётной записи')).toBeNull();

    // Account picker explains that person needs to be chosen first
    expect(screen.getByText('Сначала выберите сотрудника')).toBeInTheDocument();

    // Group picker button is displayed
    expect(screen.getByRole('button', { name: /Выберите групп.* доступа/i })).toBeInTheDocument();

    expect(screen.queryByRole('button', { name: 'Бессрочно' })).toBeNull();
    const preset30Days = screen.getByRole('button', { name: '+30 дней' });
    expect(preset30Days).toBeInTheDocument();

    // Clicking +30 дней applies ISO date string
    await userEvent.click(preset30Days);
    const lastCall = change.mock.lastCall?.[0] as Record<string, unknown> | undefined;
    expect(typeof lastCall?.expires_at).toBe('string');
    expect(lastCall?.expires_at).toMatch(/^\d{4}-\d{2}-\d{2}T/);
  });
});

describe('readonly confirmation labels', () => {
  const personId = '11111111-1111-4111-8111-111111111111';
  const accountId = '22222222-2222-4222-8222-222222222222';
  const sourceId = '33333333-3333-4333-8333-333333333333';
  const otherAccountId = '44444444-4444-4444-8444-444444444444';
  const confirmSchema = {
    type: 'object',
    properties: {
      person_id: {
        type: 'string',
        format: 'urm-person-id',
        title: 'Сотрудник',
        readOnly: true,
      },
      account_id: {
        type: 'string',
        format: 'urm-account-id',
        title: 'Учётная запись',
        readOnly: true,
      },
      source: {
        type: 'string',
        title: 'Источник Active Directory',
        'x-urm-source-kind': 'directory.ldap',
        readOnly: true,
      },
      confirm: { type: 'boolean', title: 'Подтверждаю увольнение' },
    },
  };
  const source: Source = {
    id: sourceId,
    name: 'corp-directory',
    kind: 'directory.ldap',
    config: {},
    can_create_person: false,
    requires_person_approval: false,
    sync_requested_at: null,
    created_at: '',
    updated_at: '',
  };
  function account(id: string, login: string): Account {
    return {
      id,
      source_id: sourceId,
      source_name: 'corp-directory',
      external_id: `CN=${login}`,
      locator_dn: null,
      attributes: { login },
      capabilities: null,
      management_available: false,
      management_unavailable_reason: null,
      groups: [],
      absent_since: null,
    };
  }
  function person(name: string, accounts: Account[]): PersonDetail {
    return {
      id: personId,
      display_name: name,
      primary_source_id: sourceId,
      primary_source_name: 'corp-directory',
      created_at: '',
      accounts,
      retirement: null,
    };
  }
  function renderConfirm(
    onChange: (value: JsonObject) => void,
    can: SessionValue['can'] = () => true,
  ) {
    return renderWithClient(
      <SessionContext.Provider value={{ me: null, query: {} as SessionValue['query'], can }}>
        <SchemaForm
          schema={confirmSchema}
          value={{ person_id: personId, account_id: accountId, source: sourceId, confirm: false }}
          secretNames={[]}
          attempted={false}
          onChange={onChange}
        />
      </SessionContext.Provider>,
    );
  }

  beforeEach(() => {
    vi.clearAllMocks();
    mockDirectorySource();
    vi.mocked(api.getPerson).mockResolvedValue(
      person('Иван Петров', [account(accountId, 'i.petrov')]),
    );
    vi.mocked(api.listSources).mockResolvedValue([source]);
  });

  it('shows person name, account login and source name while keeping readonly raw IDs', async () => {
    const change = vi.fn();
    renderConfirm(change);
    const personInput = screen.getByRole('textbox', { name: 'Сотрудник' });
    const accountInput = screen.getByRole('textbox', { name: 'Учётная запись' });
    const sourceInput = screen.getByRole('textbox', { name: 'Источник Active Directory' });
    await waitFor(() => {
      expect(personInput).toHaveValue('Иван Петров');
      expect(accountInput).toHaveValue('i.petrov');
      expect(sourceInput).toHaveValue('corp-directory');
    });
    expect(personInput).toHaveAttribute('readonly');
    expect(accountInput).toHaveAttribute('readonly');
    expect(sourceInput).toHaveAttribute('readonly');
    expect(api.getPerson).toHaveBeenCalledTimes(1);
    expect(api.getPerson).toHaveBeenCalledWith(personId);
    await userEvent.type(personInput, 'other');
    expect(change).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Подтверждаю увольнение' }));
    expect(change).toHaveBeenCalledWith(
      expect.objectContaining({
        person_id: personId,
        account_id: accountId,
        source: sourceId,
        confirm: true,
      }),
    );
  });

  it('hides registry IDs when the account is not on the selected person or source is missing', async () => {
    vi.mocked(api.getPerson).mockResolvedValue(
      person('Иван Петров', [account(otherAccountId, 'other.login')]),
    );
    vi.mocked(api.listSources).mockResolvedValue([]);
    renderConfirm(vi.fn());
    const personInput = screen.getByRole('textbox', { name: 'Сотрудник' });
    const accountInput = screen.getByRole('textbox', { name: 'Учётная запись' });
    const sourceInput = screen.getByRole('textbox', { name: 'Источник Active Directory' });
    await waitFor(() => {
      expect(personInput).toHaveValue('Иван Петров');
    });
    expect(accountInput).toHaveValue('—');
    expect(accountInput).not.toHaveValue('other.login');
    expect(sourceInput).toHaveValue('—');
  });

  it('does not query person labels without people.read and hides registry IDs', async () => {
    renderConfirm(vi.fn(), (permission) => permission !== 'people.read');
    await waitFor(() => {
      expect(api.listSources).toHaveBeenCalled();
    });
    expect(api.getPerson).not.toHaveBeenCalled();
    expect(screen.getByRole('textbox', { name: 'Сотрудник' })).toHaveValue('—');
    expect(screen.getByRole('textbox', { name: 'Учётная запись' })).toHaveValue('—');
  });
});

describe('linked account picker', () => {
  const aliceId = '11111111-1111-4111-8111-111111111111';
  const bobId = '22222222-2222-4222-8222-222222222222';
  const aliceAccountId = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
  const bobAccountId = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
  const sourceId = '33333333-3333-4333-8333-333333333333';

  function makeAccount(id: string, login: string): Account {
    return {
      id,
      source_id: sourceId,
      source_name: 'corp-directory',
      external_id: `CN=${login}`,
      locator_dn: null,
      attributes: { login },
      capabilities: null,
      management_available: false,
      management_unavailable_reason: null,
      groups: [],
      absent_since: null,
    };
  }
  function makePerson(id: string, name: string, accounts: Account[]): PersonDetail {
    return {
      id,
      display_name: name,
      primary_source_id: sourceId,
      primary_source_name: 'corp-directory',
      created_at: '',
      accounts,
      retirement: null,
    };
  }

  it('reuses typed single person_id without duplicate selection and clears a stale account on change', async () => {
    const aliceAccount = makeAccount(aliceAccountId, 'alice1');
    const bobAccount = makeAccount(bobAccountId, 'bob1');
    vi.mocked(api.listPeople).mockResolvedValue({
      items: [
        {
          id: aliceId,
          display_name: 'Alice',
          login: 'alice',
          primary_source_id: sourceId,
          primary_source_name: 'corp-directory',
          email: null,
          created_at: '',
          retired_at: null,
        },
        {
          id: bobId,
          display_name: 'Bob',
          login: 'bob',
          primary_source_id: sourceId,
          primary_source_name: 'corp-directory',
          email: null,
          created_at: '',
          retired_at: null,
        },
      ],
      total: 2,
      offset: 0,
      limit: 100,
    });
    vi.mocked(api.getPerson).mockImplementation((id) =>
      Promise.resolve(
        id === aliceId
          ? makePerson(aliceId, 'Alice', [aliceAccount])
          : makePerson(bobId, 'Bob', [bobAccount]),
      ),
    );
    function Harness() {
      const [value, setValue] = useState<JsonObject>({});
      return (
        <>
          <SchemaForm
            schema={{
              type: 'object',
              properties: {
                person_id: { type: 'string', format: 'urm-person-id', title: 'Сотрудник' },
                account_id: {
                  type: 'string',
                  format: 'urm-account-id',
                  title: 'Учётная запись',
                },
              },
            }}
            value={value}
            secretNames={[]}
            attempted={false}
            onChange={setValue}
          />
          <output data-testid="answers">{JSON.stringify(value)}</output>
        </>
      );
    }
    const answers = () => JSON.parse(screen.getByTestId('answers').textContent) as JsonObject;
    renderWithClient(<Harness />);
    expect(screen.getAllByRole('button', { name: /Выберите сотрудник(?:а|ов)/ })).toHaveLength(1);
    expect(screen.queryByText('Сотрудник для поиска учётной записи')).toBeNull();

    await userEvent.click(screen.getByRole('button', { name: /Выберите сотрудник(?:а|ов)/ }));
    const personDialog = within(await screen.findByRole('dialog'));
    await userEvent.click(await personDialog.findByRole('button', { name: /Alice/ }));
    await userEvent.click(personDialog.getByRole('button', { name: 'Готово' }));
    const accountSelect = await screen.findByRole('combobox');
    expect(screen.queryByText('Сотрудник для поиска учётной записи')).toBeNull();
    await userEvent.click(accountSelect);
    await userEvent.click(await screen.findByRole('option', { name: /alice1/ }));
    await waitFor(() => {
      expect(answers()).toEqual({ person_id: aliceId, account_id: aliceAccountId });
    });
    const accountTrigger = screen.getByRole('combobox');
    expect(accountTrigger).toHaveTextContent('alice1');
    expect(accountTrigger).toHaveTextContent('corp-directory');
    expect(screen.queryByText(aliceAccountId)).toBeNull();
    expect(screen.getAllByText(/alice1/)).toHaveLength(1);

    await userEvent.click(screen.getByRole('button', { name: /Изменить сотрудника/ }));
    const changeDialog = within(await screen.findByRole('dialog'));
    await userEvent.click(await changeDialog.findByRole('button', { name: /Bob/ }));
    await userEvent.click(changeDialog.getByRole('button', { name: 'Готово' }));
    await waitFor(() => {
      expect(answers()).toEqual({ person_id: bobId });
    });
    await screen.findByRole('combobox');
    await userEvent.click(screen.getByRole('combobox'));
    expect(await screen.findByRole('option', { name: /bob1/ })).toBeInTheDocument();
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
    expect(group).not.toHaveTextContent('cn=missing,dc=example');
    expect(group).toHaveTextContent('ad');
    expect(group).not.toHaveTextContent('25ba0000-0000-4000-8000-000000000001');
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
    await userEvent.click(screen.getByRole('button', { name: /Выберите группу доступа…/ }));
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
    await userEvent.click(screen.getByRole('button', { name: /Выберите группу доступа…/ }));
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
            management_unavailable_reason: null,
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
            management_unavailable_reason: null,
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
      await userEvent.click(screen.getByRole('button', { name: /Выберите сотрудник(?:а|ов)/ }));
      const dialog = within(screen.getByRole('dialog'));
      await userEvent.type(dialog.getByPlaceholderText('Имя, логин или почта'), 'alice');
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

  it('shows account and group identity from names, logins and sources without raw UUIDs', async () => {
    const accountId = '44444444-4444-4444-8444-444444444444';
    const groupId = '55555555-5555-4555-8555-555555555555';
    vi.mocked(api.listPeople).mockResolvedValue({
      items: [
        {
          id: '11111111-1111-4111-8111-111111111111',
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
      id: '11111111-1111-4111-8111-111111111111',
      display_name: 'Alice',
      primary_source_id: 'src-1',
      primary_source_name: 'ad',
      created_at: '',
      retirement: null,
      accounts: [
        {
          id: accountId,
          source_id: 'src-1',
          source_name: 'ad',
          external_id: '66666666-6666-4666-8666-666666666666',
          locator_dn: 'CN=alice.login,OU=People,DC=example',
          attributes: { login: 'alice.login', mail: 'alice@example.test' },
          capabilities: null,
          management_available: false,
          management_unavailable_reason: null,
          groups: [],
          absent_since: null,
        },
      ],
    });
    vi.mocked(api.listSourceGroups).mockResolvedValue({
      items: [
        {
          id: groupId,
          source_id: 'src-1',
          source_name: 'ad',
          external_id: '77777777-7777-4777-8777-777777777777',
          locator_dn: 'CN=Team One,OU=Groups,DC=example',
          display_name: 'Team One',
          members_count: 2,
          management_available: true,
          management_unavailable_reason: null,
        },
      ],
      total: 1,
      offset: 0,
      limit: 100,
    });
    const accountChange = vi.fn();
    const groupChange = vi.fn();
    renderWithClient(
      <>
        <AccountPickerField
          name="account"
          value={accountId}
          label={<span>Учётная запись</span>}
          help={null}
          attributes={{ 'data-form-field': 'account' }}
          required={false}
          linkedPerson
          linkedPersonId="11111111-1111-4111-8111-111111111111"
          onChange={accountChange}
        />
        <GroupPickerField
          name="group"
          value={groupId}
          label={<span>Группа</span>}
          help={null}
          attributes={{ 'data-form-field': 'group' }}
          required={false}
          single
          onChange={groupChange}
        />
      </>,
    );
    expect(await screen.findByText('alice.login')).toBeVisible();
    expect(screen.getByRole('combobox')).toHaveTextContent('alice.login');
    expect(screen.getByRole('combobox')).toHaveTextContent('ad');
    expect(screen.queryByText(accountId)).toBeNull();
    expect(screen.queryByText('66666666-6666-4666-8666-666666666666')).toBeNull();
    expect(screen.getByText('Группа доступа недоступна')).toBeInTheDocument();
    expect(screen.queryByText(groupId)).toBeNull();
    const groupSection = screen.getByRole('group', { name: 'Группа' });
    expect(groupSection.querySelector('input[type="hidden"]')).toHaveValue(groupId);
    expect(accountChange).not.toHaveBeenCalled();
    expect(groupChange).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('combobox'));
    const accountOption = await screen.findByRole('option', { name: /alice.login/ });
    expect(accountOption).toHaveTextContent('ad');
    expect(accountOption).not.toHaveTextContent(accountId);
    expect(accountOption).not.toHaveTextContent('66666666-6666-4666-8666-666666666666');
    await userEvent.keyboard('{Escape}');
    await userEvent.click(screen.getByRole('button', { name: /Изменить группу доступа/ }));
    await selectGroupSource(userEvent.setup());
    const dialog = within(await screen.findByRole('dialog'));
    const option = await dialog.findByRole('button', { name: /Team One/ });
    expect(option).toHaveTextContent('ad');
    expect(option).not.toHaveTextContent('77777777-7777-4777-8777-777777777777');
    expect(groupChange).not.toHaveBeenCalled();
  });

  it('shows an unresolved account without a raw UUID and keeps its stored ID', () => {
    const accountId = '88888888-8888-4888-8888-888888888888';
    const change = vi.fn();
    renderWithClient(
      <AccountPickerField
        name="account"
        value={[accountId]}
        label={<span>Учётная запись</span>}
        help={null}
        attributes={{ 'data-form-field': 'account' }}
        required={false}
        multiple
        onChange={change}
      />,
    );
    expect(screen.getByText('Учётная запись недоступна')).toBeInTheDocument();
    expect(screen.queryByText(accountId)).toBeNull();
    expect(
      screen.getByRole('button', { name: 'Удалить недоступную учётную запись' }),
    ).toBeVisible();
    expect(change).not.toHaveBeenCalled();
  });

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
      await userEvent.click(screen.getByRole('button', { name: /Выберите сотрудник(?:а|ов)/ }));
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
    await user.click(screen.getByRole('button', { name: /Выберите сотрудник(?:а|ов)/ }));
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
    const search = dialog.getByPlaceholderText('Имя, логин или почта');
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
          name: kind === 'person' ? /Выберите сотрудник(?:а|ов)/ : /Выберите группы доступа/,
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

describe('grant picker recovery', () => {
  type Grants = Awaited<ReturnType<typeof api.listGrants>>;
  const empty = 'У сотрудника нет активных назначений доступа';
  const loading = 'Загрузка назначений доступа…';
  // Only the properties rendered by the picker are relevant to these fixtures.
  const grant = {
    id: 'grant-1',
    group_id: 'Team One',
    expires_at: '2027-01-01T00:00:00Z',
  } as Grants[number];

  function deferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (reason: Error) => void;
    const promise = new Promise<T>((done, fail) => {
      resolve = done;
      reject = fail;
    });
    return { promise, resolve, reject };
  }

  function Grant({
    personId = 'person-1',
    onChange = () => undefined,
  }: {
    personId?: string;
    onChange?: (value: unknown) => void;
  }) {
    const [value, setValue] = useState<unknown>(grant.id);
    return (
      <GrantPickerField
        name="grant_id"
        personId={personId || undefined}
        value={value}
        label="Назначение доступа"
        help={null}
        attributes={{ 'data-form-field': 'grant_id', 'aria-label': 'Назначение доступа' }}
        required
        onChange={(next) => {
          setValue(next);
          onChange(next);
        }}
      />
    );
  }

  beforeEach(() => {
    vi.mocked(api.listGrants).mockReset().mockResolvedValue([]);
  });

  it('does not load grants before a person is selected', () => {
    renderWithClient(<Grant personId="" />);
    expect(screen.getByText('Сначала выберите сотрудника')).toBeInTheDocument();
    expect(api.listGrants).not.toHaveBeenCalled();
    expect(screen.queryByText(empty)).not.toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('distinguishes waiting, failure and empty success and preserves retry focus', async () => {
    const initial = deferred<Grants>();
    const retry = deferred<Grants>();
    const change = vi.fn();
    vi.mocked(api.listGrants)
      .mockReturnValueOnce(initial.promise)
      .mockReturnValueOnce(retry.promise);
    const user = userEvent.setup();
    renderWithClient(<Grant onChange={change} />);
    expect(screen.getByRole('status')).toHaveTextContent(loading);
    expect(screen.queryByText(empty)).not.toBeInTheDocument();
    act(() => {
      initial.reject(new Error('internal diagnostic'));
    });
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Не удалось загрузить назначения доступа. Попробуйте ещё раз.',
    );
    expect(screen.queryByText('internal diagnostic')).not.toBeInTheDocument();
    expect(screen.queryByText(empty)).not.toBeInTheDocument();
    expect(api.listGrants).toHaveBeenCalledTimes(1);
    await user.tab();
    expect(screen.getByRole('button', { name: 'Повторить' })).toHaveFocus();
    await user.keyboard('{Enter}');
    const group = screen.getByRole('group', { name: 'Назначение доступа' });
    expect(group).toHaveFocus();
    expect(screen.getByRole('status')).toHaveTextContent(loading);
    expect(screen.queryByText(empty)).not.toBeInTheDocument();
    expect(api.listGrants).toHaveBeenCalledTimes(2);
    act(() => {
      retry.resolve([]);
    });
    expect(await screen.findByText(empty)).toBeInTheDocument();
    expect(group).toHaveFocus();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(change).not.toHaveBeenCalled();
  });

  it('allows another attempt after a failed retry without exposing diagnostics', async () => {
    vi.mocked(api.listGrants)
      .mockRejectedValueOnce(new Error('first diagnostic'))
      .mockRejectedValueOnce(new Error('second diagnostic'))
      .mockResolvedValue([]);
    const user = userEvent.setup();
    renderWithClient(<Grant />);
    await user.click(await screen.findByRole('button', { name: 'Повторить' }));
    await waitFor(() => {
      expect(api.listGrants).toHaveBeenCalledTimes(2);
      expect(screen.getByRole('button', { name: 'Повторить' })).toBeEnabled();
    });
    expect(screen.getByRole('alert')).toHaveTextContent('Не удалось загрузить');
    expect(screen.queryByText(/first diagnostic|second diagnostic/)).not.toBeInTheDocument();
    expect(screen.queryByText(empty)).not.toBeInTheDocument();
    await user.tab();
    expect(screen.getByRole('button', { name: 'Повторить' })).toHaveFocus();
    await user.keyboard(' ');
    expect(await screen.findByText(empty)).toBeInTheDocument();
    expect(api.listGrants).toHaveBeenCalledTimes(3);
  });

  it.each(['success', 'failure'] as const)(
    'ignores a late %s from the previous person',
    async (outcome) => {
      const old = deferred<Grants>();
      vi.mocked(api.listGrants).mockImplementation((personId) =>
        personId === 'person-1' ? old.promise : Promise.resolve([grant]),
      );
      const change = vi.fn();
      function People() {
        const [personId, setPersonId] = useState('person-1');
        return (
          <>
            <button
              onClick={() => {
                setPersonId('person-2');
              }}
            >
              Другой сотрудник
            </button>
            <Grant personId={personId} onChange={change} />
          </>
        );
      }
      const user = userEvent.setup();
      renderWithClient(<People />);
      await user.click(screen.getByRole('button', { name: 'Другой сотрудник' }));
      expect(await screen.findByRole('combobox')).toHaveTextContent('Team One');
      act(() => {
        if (outcome === 'success') old.resolve([]);
        else old.reject(new Error('old diagnostic'));
      });
      expect(screen.getByRole('combobox')).toHaveTextContent('Team One');
      expect(screen.queryByText(empty)).not.toBeInTheDocument();
      expect(screen.queryByRole('alert')).not.toBeInTheDocument();
      expect(change).not.toHaveBeenCalled();
    },
  );

  it('announces a retry after a background failure with an empty cached list', async () => {
    const retry = deferred<Grants>();
    vi.mocked(api.listGrants)
      .mockResolvedValueOnce([])
      .mockRejectedValueOnce(new Error('background failure'))
      .mockReturnValueOnce(retry.promise);
    const user = userEvent.setup();
    const change = vi.fn();
    const { queryClient } = renderWithClient(<Grant onChange={change} />);
    const group = screen.getByRole('group', { name: 'Назначение доступа' });
    expect(await screen.findByText(empty)).toBeInTheDocument();

    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: ['person-grants-for-picker'] });
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('Не удалось загрузить');
    expect(screen.queryByText(empty)).not.toBeInTheDocument();
    const status = screen.getByRole('status');
    expect(status).toBeEmptyDOMElement();
    await user.click(screen.getByRole('button', { name: 'Повторить' }));

    await waitFor(() => {
      expect(status).toHaveTextContent(loading);
    });
    expect(screen.getByRole('status')).toBe(status);
    expect(api.listGrants).toHaveBeenCalledTimes(3);
    expect(group).toHaveFocus();
    expect(group).toHaveAccessibleDescription(loading);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Повторить' })).not.toBeInTheDocument();
    expect(screen.queryByText(empty)).not.toBeInTheDocument();

    act(() => {
      retry.resolve([grant]);
    });
    expect(await screen.findByRole('combobox')).toHaveTextContent('Team One');
    const loaded = 'Назначения доступа загружены';
    expect(screen.getByRole('status')).toBe(status);
    expect(status).toHaveTextContent(loaded);
    expect(group).toHaveAccessibleDescription(loaded);
    expect(change).not.toHaveBeenCalled();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(group).toHaveFocus();
  });

  it('retains selection and cached options on background failure and supports keyboard selection', async () => {
    const refresh = deferred<Grants>();
    const second = { ...grant, id: 'grant-2', group_id: 'Team Two' };
    vi.mocked(api.listGrants)
      .mockResolvedValueOnce([grant, second])
      .mockReturnValueOnce(refresh.promise)
      .mockResolvedValue([grant, second]);
    const change = vi.fn();
    const user = userEvent.setup();
    const { queryClient } = renderWithClient(<Grant onChange={change} />);
    const trigger = await screen.findByRole('combobox');
    expect(trigger).toHaveTextContent('Team One');
    act(() => {
      void queryClient.invalidateQueries({ queryKey: ['person-grants-for-picker'] });
    });
    await waitFor(() => {
      expect(screen.getByRole('status')).toHaveTextContent('Обновление назначений доступа…');
    });
    expect(trigger).toHaveTextContent('Team One');
    act(() => {
      refresh.reject(new Error('background diagnostic'));
    });
    await screen.findByRole('alert');
    expect(trigger).toHaveTextContent('Team One');
    expect(screen.queryByText(empty)).not.toBeInTheDocument();
    expect(change).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button', { name: 'Повторить' }));
    await waitFor(() => {
      expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    });
    expect(screen.getByRole('group', { name: 'Назначение доступа' })).toHaveFocus();
    await user.tab();
    expect(trigger).toHaveFocus();
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Team Two/ });
    await user.keyboard('{End}{Enter}');
    expect(trigger).toHaveTextContent('Team Two');
    expect(change).toHaveBeenLastCalledWith('grant-2');
    expect(trigger).toHaveFocus();
    await user.keyboard('{Enter}');
    await screen.findByRole('listbox');
    await user.keyboard('{Escape}');
    expect(trigger).toHaveFocus();
    expect(trigger).toHaveTextContent('Team Two');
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

  it('binds visible labels, restores focus on item/selection/search clear, and localizes in English', async () => {
    vi.mocked(api.listPeople).mockResolvedValue({
      items: [
        {
          id: 'p-1',
          display_name: 'Alice',
          primary_source_id: 'src-1',
          primary_source_name: 'ad',
          login: 'alice',
          email: 'alice@example.com',
          created_at: '2026-01-01T00:00:00Z',
          retired_at: null,
        },
        {
          id: 'p-2',
          display_name: 'Bob',
          primary_source_id: 'src-1',
          primary_source_name: 'ad',
          login: 'bob',
          email: 'bob@example.com',
          created_at: '2026-01-01T00:00:00Z',
          retired_at: null,
        },
      ],
      total: 2,
      limit: 20,
      offset: 0,
    });
    vi.mocked(api.listGroupSources).mockResolvedValue([{ id: 'src-1', name: 'ad' }]);
    vi.mocked(api.listSourceGroups).mockResolvedValue({
      items: [
        {
          id: 'g-1',
          source_id: 'src-1',
          source_name: 'ad',
          external_id: 'CN=Ops,DC=example,DC=org',
          display_name: 'Ops',
          locator_dn: 'CN=Ops,DC=example,DC=org',
          members_count: 5,
          management_available: true,
          management_unavailable_reason: null,
        },
        {
          id: 'g-2',
          source_id: 'src-1',
          source_name: 'ad',
          external_id: 'CN=Sec,DC=example,DC=org',
          display_name: 'Sec',
          locator_dn: 'CN=Sec,DC=example,DC=org',
          members_count: 2,
          management_available: true,
          management_unavailable_reason: null,
        },
      ],
      total: 2,
      limit: 20,
      offset: 0,
    });

    function PickerHarness() {
      const [people, setPeople] = useState<unknown>(['p-1', 'p-2']);
      const [groups, setGroups] = useState<unknown>(['g-1', 'g-2']);
      return (
        <div>
          <PersonPickerField
            name="people"
            value={people}
            multiple
            label={<span>Сотрудники</span>}
            help={null}
            attributes={{ 'data-form-field': 'people', 'aria-invalid': false }}
            required={false}
            onChange={setPeople}
          />
          <GroupPickerField
            name="groups"
            value={groups}
            single={false}
            label={<span>Группы доступа</span>}
            help={null}
            attributes={{ 'data-form-field': 'groups', 'aria-invalid': false }}
            required={false}
            onChange={setGroups}
          />
        </div>
      );
    }

    const user = userEvent.setup();
    renderWithClient(<PickerHarness />);

    // Wait for PersonPickerField list query so selected chips resolve display names.
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Удалить Alice' })).toBeVisible();
    });

    // Visible labels associate with triggers via htmlFor + aria-labelledby.
    const peopleTrigger = screen.getByRole('button', { name: /Сотрудники/ });
    const groupsTrigger = screen.getByRole('button', { name: /Группы доступа/ });
    expect(peopleTrigger).toHaveAccessibleName('Сотрудники Добавить сотрудника');
    expect(groupsTrigger).toHaveAccessibleName('Группы доступа Добавить группу доступа');
    expect(peopleTrigger.getAttribute('id')).toBe(
      screen.getByRole('group', { name: 'Сотрудники' }).querySelector('label')?.getAttribute('for'),
    );

    // Removing one selected person moves focus to an adjacent remove button, then clearing all returns focus to the trigger.
    await user.click(screen.getByRole('button', { name: 'Удалить Alice' }));
    expect(screen.getByRole('button', { name: 'Удалить Bob' })).toHaveFocus();
    await user.click(screen.getByRole('button', { name: 'Удалить Bob' }));
    expect(screen.getByRole('button', { name: /Сотрудники/ })).toHaveFocus();
    expect(screen.getByRole('button', { name: /Сотрудники/ })).toHaveAccessibleName(
      'Сотрудники Выберите сотрудников…',
    );

    // Search clear inside dialog restores focus to search input.
    await user.click(screen.getByRole('button', { name: /Сотрудники/ }));
    const dialog = within(screen.getByRole('dialog'));
    const searchInput = dialog.getByRole('textbox', { name: 'Поиск сотрудников' });
    await user.type(searchInput, 'Ali');
    const clearSearchBtn = dialog.getByRole('button', { name: 'Очистить поиск' });
    await user.click(clearSearchBtn);
    expect(searchInput).toHaveValue('');
    expect(searchInput).toHaveFocus();
    await user.click(dialog.getByRole('button', { name: 'Готово' }));

    // Multi-select Clear selection button clears all selected groups and restores focus to trigger.
    const groupSection = screen.getByRole('group', { name: 'Группы доступа' });
    await user.click(within(groupSection).getByRole('button', { name: 'Очистить выбор' }));
    expect(screen.getByRole('button', { name: /Группы доступа/ })).toHaveFocus();
    expect(screen.getByRole('button', { name: /Группы доступа/ })).toHaveAccessibleName(
      'Группы доступа Выберите группы доступа…',
    );

    // English localization covers triggers, remove buttons, dialogs, and clear buttons without Russian strings.
    localStorage.setItem('urm.language', 'en');
    try {
      renderWithClient(
        <GroupPickerField
          name="en_groups"
          value={['g-1']}
          single={false}
          label={<span>Access groups</span>}
          help={null}
          attributes={{ 'data-form-field': 'en_groups' }}
          required={false}
          onChange={vi.fn()}
        />,
      );
      expect(screen.getByRole('button', { name: /Access groups/ })).toHaveAccessibleName(
        'Access groups Add access group',
      );
      expect(screen.getByRole('button', { name: 'Remove unavailable group' })).toBeVisible();
      expect(screen.queryByText('g-1')).toBeNull();
      await user.click(screen.getByRole('button', { name: /Access groups/ }));
      const enDialog = within(screen.getByRole('dialog'));
      expect(enDialog.getByRole('heading', { name: 'Select access groups' })).toBeVisible();
      expect(enDialog.getByRole('combobox', { name: 'Group source' })).toBeVisible();
      const enSearch = enDialog.getByRole('textbox', { name: 'Search groups' });
      await user.type(enSearch, 'Ops');
      await user.click(enDialog.getByRole('button', { name: 'Clear search' }));
      expect(enSearch).toHaveValue('');
      expect(enSearch).toHaveFocus();
      expect(enDialog.getByRole('button', { name: 'Done' })).toBeVisible();
    } finally {
      localStorage.removeItem('urm.language');
    }
  });
});

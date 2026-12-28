import { useState, type ReactNode } from 'react';
import { fireEvent, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import { api, type PersonDetail } from '@/api';
import { createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { renderWithProviders } from '@/test/render';
import { Route } from './people.$id';

const params = vi.hoisted(() => ({ id: '11111111-1111-4111-8111-111111111111' }));
vi.mock('@tanstack/react-router', () =>
  createRouterMock({ pathname: '/people/person-1', params, search: {} }),
);
vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).createApiMock(importOriginal, {
    getPerson: vi.fn(),
    listGrants: vi.fn().mockResolvedValue([]),
    retirePerson: vi.fn(),
    listTemplates: vi.fn(),
    getRunForm: vi.fn(),
  }),
);
vi.mock('@/components/urm/app-shell', () => ({
  AppShell: ({
    title,
    subtitle,
    children,
    actions,
  }: {
    title: ReactNode;
    subtitle: ReactNode;
    children: ReactNode;
    actions: ReactNode;
  }) => (
    <main>
      <h1>{title}</h1>
      <p>{subtitle}</p>
      {actions}
      {children}
    </main>
  ),
}));
vi.mock('@/components/urm/access-inventory', () => ({
  AccessInventory: ({ personId }: { personId: string }) => (
    <section aria-label="current access" data-person={personId}>
      <input aria-label="access search draft" />
    </section>
  ),
}));
const session = vi.hoisted(() => ({ permissions: ['people.read'] }));
vi.mock('@/hooks/use-session', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  useSession: () => ({ can: (permission: string) => session.permissions.includes(permission) }),
}));

const account: PersonDetail['accounts'][number] = {
  id: '22222222-2222-4222-8222-222222222222',
  source_id: 'directory-1',
  source_name: 'Main directory',
  external_id: '550e8400-e29b-41d4-a716-446655440001',
  locator_dn: 'cn=anna,ou=People,dc=example',
  attributes: {},
  capabilities: null,
  management_available: false,
  management_unavailable_reason: null,
  groups: [
    {
      id: '33333333-3333-4333-8333-333333333333',
      external_id: '550e8400-e29b-41d4-a716-446655440002',
      locator_dn: 'cn=first,dc=example',
    },
  ],
  absent_since: null,
};
const secondGroup = {
  id: '55555555-5555-4555-8555-555555555555',
  external_id: '550e8400-e29b-41d4-a716-446655440003',
  locator_dn: 'cn=second-group,dc=example',
};
const secondAccount = {
  ...account,
  id: '44444444-4444-4444-8444-444444444444',
  source_name: 'Second directory',
  external_id: '550e8400-e29b-41d4-a716-446655440004',
  locator_dn: 'cn=second,dc=example',
  groups: [secondGroup],
};
const person: PersonDetail = {
  id: '11111111-1111-4111-8111-111111111111',
  display_name: 'Анна Ковалёва',
  primary_source_id: 'directory-1',
  primary_source_name: 'Main directory',
  created_at: '2026-10-01T09:00:00Z',
  retirement: null,
  accounts: [account, secondAccount],
};

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  session.permissions = ['people.read'];
  params.id = person.id;
  vi.mocked(api.getPerson).mockResolvedValue(person);
  vi.mocked(api.listTemplates).mockResolvedValue([{ name: 'demo', published: true }] as Awaited<
    ReturnType<typeof api.listTemplates>
  >);
});

it('places identity and current access before accounts, without discarding the access draft on disclosure', async () => {
  renderRoutePage({ Route }, { withSession: false });
  expect(await screen.findByRole('heading', { level: 1, name: person.display_name })).toBeVisible();
  expect(screen.getAllByText('Main directory')[0]).toBeVisible();
  const accounts = screen.getByRole('heading', { name: 'Учётные записи' }).closest('details');
  if (!accounts) throw new Error('Accounts disclosure missing');
  expect(accounts).not.toHaveAttribute('open');
  const access = screen.getByRole('region', { name: 'current access' });
  expect(access).toHaveAttribute('data-person', person.id);
  expect(access.compareDocumentPosition(accounts) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  const search = screen.getByRole('textbox', { name: 'access search draft' });
  await userEvent.type(search, 'retained group');
  await userEvent.click(screen.getByText('Учётные записи'));
  await userEvent.click(screen.getByText('Учётные записи'));
  expect(search).toHaveValue('retained group');
  expect(screen.getByText('Locator DN: cn=anna,ou=People,dc=example')).not.toBeVisible();
  expect(screen.queryByRole('button', { name: 'Выдать доступ' })).toBeNull();
});

it('opens accounts with an absent account so the actionable warning is not concealed', async () => {
  vi.mocked(api.getPerson).mockResolvedValue({
    ...person,
    accounts: [{ ...account, absent_since: '2026-10-02T09:00:00Z' }],
  });
  renderRoutePage({ Route }, { withSession: false });
  await screen.findByRole('heading', { name: person.display_name });
  expect(screen.getByText('Учётные записи').closest('details')).toHaveAttribute('open');
  expect(screen.getByText(/нет в источнике с/)).toBeVisible();
});

it('shows immutable account and group IDs separately from locators and launches by registry ID', async () => {
  session.permissions.push('runs.start', 'access.manage');
  const groupId = '77777777-7777-4777-8777-777777777777';
  vi.mocked(api.getPerson).mockResolvedValue({
    ...person,
    accounts: [
      {
        ...account,
        external_id: '550e8400-e29b-41d4-a716-446655440005',
        locator_dn: 'cn=missing-account,dc=example',
        management_available: false,
        groups: [
          {
            id: groupId,
            external_id: '550e8400-e29b-41d4-a716-446655440006',
            locator_dn: 'cn=missing-group,dc=example',
          },
        ],
      },
    ],
  });
  vi.mocked(api.getRunForm).mockResolvedValue({
    state: 'ready',
    revision: 7,
    schema: {
      type: 'object',
      properties: {
        subject: { type: 'string', format: 'urm-group-id', title: 'Subject', readOnly: true },
      },
      required: ['subject'],
      additionalProperties: false,
    },
  });
  renderRoutePage({ Route }, { withSession: false });
  await screen.findByRole('heading', { name: person.display_name });
  await userEvent.click(screen.getByText('Учётные записи'));
  expect(screen.getByText('Locator DN: cn=missing-account,dc=example')).not.toBeVisible();
  for (const summary of screen.getAllByText('Технические сведения')) {
    await userEvent.click(summary);
  }
  expect(screen.getByText('Locator DN: cn=missing-account,dc=example')).toBeVisible();
  const search = screen.getByRole('searchbox', { name: /Поиск групп/ });
  await userEvent.type(search, 'no-match');
  expect(screen.getByText('Группы не найдены')).toBeVisible();
  await userEvent.clear(search);
  await userEvent.click(screen.getByRole('button', { name: 'Подробности: missing-group' }));
  expect(
    screen.getByText(
      /External ID: 550e8400-e29b-41d4-a716-446655440006 · Locator DN: cn=missing-group,dc=example/,
    ),
  ).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: /Запустить процесс — missing-group/ }));
  await userEvent.click(await screen.findByRole('button', { name: 'demo' }));
  expect(await screen.findByLabelText('Subject')).toHaveValue('missing-group');
});

it('does not request person data without people.read', async () => {
  session.permissions = [];
  renderRoutePage({ Route }, { withSession: false });
  await screen.findByText('people.read', { exact: false });
  expect(api.getPerson).not.toHaveBeenCalled();
});

it.each([{ permissions: ['access.manage'] }, { permissions: [] }])(
  'does not offer access processes with incomplete launch permissions $permissions',
  async ({ permissions }) => {
    session.permissions.push(...permissions);
    renderRoutePage({ Route }, { withSession: false });
    await screen.findByRole('heading', { name: person.display_name });
    expect(screen.queryByRole('button', { name: 'Запустить процесс' })).toBeNull();
  },
);

it.each([
  { kind: 'person', button: 'Запустить процесс', id: person.id },
  {
    kind: 'account',
    button: 'Запустить процесс — Second directory second',
    id: secondAccount.id,
  },
  {
    kind: 'group',
    button: 'Запустить процесс — second-group (Second directory)',
    id: secondGroup.id,
  },
] as const)('shows the selected $kind in the common picker', async ({ kind, button }) => {
  session.permissions.push('runs.start', 'access.manage');
  vi.mocked(api.getRunForm).mockResolvedValue({
    state: 'ready',
    revision: 7,
    schema: {
      type: 'object',
      properties: {
        subject: { type: 'string', format: `urm-${kind}-id`, title: 'Subject', readOnly: true },
      },
      required: ['subject'],
      additionalProperties: false,
    },
  });
  renderRoutePage({ Route }, { withSession: false });
  await screen.findByRole('heading', { name: person.display_name });
  if (kind !== 'person') await userEvent.click(screen.getByText('Учётные записи'));
  await userEvent.click(screen.getByRole('button', { name: button }));
  await userEvent.click(await screen.findByRole('button', { name: 'demo' }));
  expect(await screen.findByLabelText('Subject')).toHaveValue(
    kind === 'person'
      ? person.display_name
      : kind === 'account'
        ? 'Second directory · second'
        : 'second-group',
  );
});

it('offers person and account but not group launch with runs.start alone', async () => {
  session.permissions.push('runs.start');
  renderRoutePage({ Route }, { withSession: false });
  await screen.findByRole('heading', { name: person.display_name });
  await userEvent.click(screen.getByText('Учётные записи'));
  expect(screen.getByRole('button', { name: 'Запустить процесс' })).toBeVisible();
  expect(
    screen.getByRole('button', { name: /Запустить процесс — Second directory/ }),
  ).toBeVisible();
  expect(screen.queryByRole('button', { name: /Запустить процесс — second-group/ })).toBeNull();
});

it('closes an account launch when navigating to another person', async () => {
  session.permissions.push('runs.start', 'access.manage');
  const Component = (Route as unknown as { options: { component: () => ReactNode } }).options
    .component;
  function NavigationHarness() {
    const [, setVersion] = useState(0);
    return (
      <>
        <button
          onClick={() => {
            params.id = '66666666-6666-4666-8666-666666666666';
            setVersion(1);
          }}
        >
          Navigate
        </button>
        <Component />
      </>
    );
  }
  renderWithProviders(<NavigationHarness />, { withSession: false });
  await screen.findByRole('heading', { name: person.display_name });
  await userEvent.click(screen.getByText('Учётные записи'));
  await userEvent.click(
    screen.getByRole('button', { name: /Запустить процесс — Second directory/ }),
  );
  expect(await screen.findByRole('dialog')).toBeVisible();
  vi.mocked(api.getPerson).mockResolvedValue({
    ...person,
    id: '66666666-6666-4666-8666-666666666666',
    display_name: 'Другой человек',
  });
  fireEvent.click(screen.getByText('Navigate'));
  await screen.findByRole('heading', { name: 'Другой человек' });
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('offers process launch without granting template publication authority', async () => {
  session.permissions.push('runs.start', 'access.manage');
  renderRoutePage({ Route }, { withSession: false });
  await screen.findByRole('heading', { name: person.display_name });
  expect(screen.getByRole('button', { name: 'Запустить процесс' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Выдать доступ' })).toBeNull();
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('offers scoped grants without exposing administration to a delegated operator', async () => {
  session.permissions.push('runs.start', 'access.manage', 'access.read');
  vi.mocked(api.getPerson).mockResolvedValue({
    ...person,
    accounts: [{ ...account, management_available: true }],
  });
  renderRoutePage({ Route }, { withSession: false });
  await userEvent.click(await screen.findByRole('button', { name: 'Выдать доступ' }));
  expect(await screen.findByRole('dialog')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Действия с человеком' })).toBeNull();
  expect(api.listTemplates).toHaveBeenCalledWith({ published_only: true });
});

it('preserves retirement reason and requires destructive confirmation', async () => {
  session.permissions.push('people.manage');
  renderRoutePage({ Route }, { withSession: false });
  await userEvent.click(await screen.findByRole('button', { name: 'Действия с человеком' }));
  await userEvent.click(await screen.findByRole('menuitem', { name: /Уволить/ }));
  expect(await screen.findByRole('dialog')).toBeVisible();
  const reason = screen.getByRole('textbox', { name: /Причина/ });
  await userEvent.type(reason, 'Approved request');
  expect(reason).toHaveValue('Approved request');
  expect(api.retirePerson).not.toHaveBeenCalled();
});

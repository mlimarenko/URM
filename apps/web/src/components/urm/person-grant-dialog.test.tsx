import { fireEvent, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import { ApiError, type DirectoryGroup } from '@/api';
import { ACCESS_PERSON, MANAGED_GRANT } from '@/test/access-fixtures';
import { renderWithProviders } from '@/test/render';
import { PersonGrantDialog } from './person-grant-dialog';

const calls = vi.hoisted(() => ({
  listGrants: vi.fn(),
  listTemplates: vi.fn(),
  getRunForm: vi.fn(),
  listSourceGroups: vi.fn(),
  checkAccessEligibility: vi.fn(),
  preflightTemplate: vi.fn(),
  runTemplate: vi.fn(),
}));
vi.mock('@/api', async (original) => (await import('@/test/mocks')).createApiMock(original, calls));
vi.mock('@tanstack/react-router', async () =>
  (await import('@/test/mocks')).createRouterMock({ pathname: '/people/id' }),
);

const [fixtureAccount] = ACCESS_PERSON.accounts;
if (!fixtureAccount) throw new Error('Missing account fixture');
const account = { ...fixtureAccount, id: '11111111-1111-4111-8111-111111111111' };
const person = {
  ...ACCESS_PERSON,
  id: '22222222-2222-4222-8222-222222222222',
  accounts: [account],
};
const groups: DirectoryGroup[] = ['Design', 'Finance', 'HR', 'Read only', 'Other source'].map(
  (display_name, i) => ({
    id: `33333333-3333-4333-8333-33333333333${String(i)}`,
    display_name,
    external_id: `immutable-${String(i)}`,
    source_name: account.source_name,
    source_id: i === 4 ? 'other' : account.source_id,
    locator_dn: null,
    management_available: i !== 3,
    management_unavailable_reason: null,
    members_count: 0,
  }),
);
const schema = {
  type: 'object',
  additionalProperties: false,
  required: ['person_id', 'account_id', 'group_id'],
  properties: {
    person_id: { type: 'string', format: 'urm-person-id' },
    account_id: { type: 'string', format: 'urm-account-id' },
    group_id: { type: 'string', format: 'urm-group-id' },
    expires_at: { type: 'string' },
  },
};

beforeEach(() => {
  vi.resetAllMocks();
  calls.listGrants.mockResolvedValue([]);
  localStorage.setItem('urm.language', 'ru');
  calls.listTemplates.mockResolvedValue([
    { name: 'access-grant', is_system: true, published: true, revision: 7 },
  ]);
  calls.getRunForm.mockResolvedValue({ state: 'ready', revision: 7, schema });
  calls.listSourceGroups.mockResolvedValue({ items: groups, total: groups.length });
  calls.checkAccessEligibility.mockResolvedValue({ eligible: true, reason: null });
  calls.preflightTemplate.mockResolvedValue({ valid: true, issues: [] });
  calls.runTemplate.mockResolvedValue({ id: 'request-id' });
});

it('explains read-only OpenLDAP groups without preparing a grant', () => {
  const ldap = {
    ...account,
    management_available: false,
    management_unavailable_reason:
      'OpenLDAP membership writes are unavailable because member DNs can be reused',
  };
  renderWithProviders(
    <PersonGrantDialog person={{ ...person, accounts: [ldap] }} onClose={vi.fn()} />,
  );
  expect(screen.getByText(/Группы OpenLDAP доступны только для просмотра/)).toBeVisible();
  expect(screen.queryByRole('checkbox')).toBeNull();
  expect(calls.listTemplates).not.toHaveBeenCalled();
  expect(calls.listSourceGroups).not.toHaveBeenCalled();
  expect(calls.checkAccessEligibility).not.toHaveBeenCalled();
  expect(calls.runTemplate).not.toHaveBeenCalled();
});

async function reviewTwo() {
  const user = userEvent.setup();
  renderWithProviders(<PersonGrantDialog person={person} onClose={vi.fn()} />);
  await user.click(await screen.findByRole('checkbox', { name: 'Design' }));
  await user.click(screen.getByRole('checkbox', { name: 'Finance' }));
  const deadline = new Date();
  deadline.setFullYear(deadline.getFullYear() + 1);
  const value = `${String(deadline.getFullYear())}-02-01T10:00`;
  fireEvent.change(screen.getByLabelText('Дата и время окончания'), { target: { value } });
  await user.click(screen.getByRole('button', { name: 'Проверить выбор' }));
  expect(calls.runTemplate).not.toHaveBeenCalled();
  return { user, expiry: new Date(value).toISOString() };
}

it('submits each selection once with the pinned revision and shared term, not as a completed grant', async () => {
  const { user, expiry } = await reviewTwo();
  await user.dblClick(screen.getByRole('button', { name: 'Запросить доступы: 2' }));
  await screen.findByText('Результат отправки');
  expect(calls.runTemplate).toHaveBeenCalledTimes(2);
  expect(screen.getAllByText(/Заявка на запуск принята/)).toHaveLength(2);
  for (const [index, group] of groups.slice(0, 2).entries()) {
    const ids = { person_id: person.id, account_id: account.id, group_id: group.id };
    expect(calls.checkAccessEligibility).toHaveBeenNthCalledWith(index + 1, {
      action: 'access.grant',
      ...ids,
    });
    const args = ['access-grant', { ...ids, expires_at: expiry }, 7];
    expect(calls.preflightTemplate).toHaveBeenNthCalledWith(index + 1, ...args);
    expect(calls.runTemplate).toHaveBeenNthCalledWith(index + 1, ...args);
  }
});

it('blocks observed membership, wrong sources and unsupported groups before submission', async () => {
  const [first] = groups;
  if (!first) throw new Error('Missing group fixture');
  const existing = { ...first, id: 'group' };
  calls.listSourceGroups.mockResolvedValue({ items: [existing, ...groups.slice(1)], total: 5 });
  renderWithProviders(<PersonGrantDialog person={person} onClose={vi.fn()} />);
  expect(await screen.findByRole('checkbox', { name: /Design/ })).toBeDisabled();
  for (const name of [/Read only/, /Other source/])
    expect(screen.getByRole('checkbox', { name })).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Проверить выбор' })).toBeDisabled();
});

it('blocks existing grants before the next directory sync', async () => {
  calls.listGrants.mockResolvedValue([
    { ...MANAGED_GRANT, account_id: account.id, person_id: person.id, group_id: groups[0]?.id },
  ]);
  renderWithProviders(<PersonGrantDialog person={person} onClose={vi.fn()} />);
  expect(await screen.findByRole('checkbox', { name: /Design/ })).toBeDisabled();
  expect(screen.getByRole('checkbox', { name: 'Finance' })).toBeEnabled();
});

it('does not send denied rows or retry an uncertain submission', async () => {
  calls.checkAccessEligibility.mockResolvedValueOnce({
    eligible: false,
    reason: 'target_unavailable',
  });
  calls.runTemplate.mockRejectedValueOnce(new ApiError(503, 'unavailable'));
  const { user } = await reviewTwo();
  await user.click(screen.getByRole('button', { name: 'Запросить доступы: 2' }));
  await screen.findByText('Результат отправки');
  expect(screen.getByText(/Не отправлено/)).toBeVisible();
  expect(screen.getByText(/Ответ не получен/)).toBeVisible();
  expect(calls.preflightTemplate).toHaveBeenCalledTimes(1);
  expect(calls.runTemplate).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole('button', { name: /Запросить доступы/ })).toBeNull();
});

it('submits only permitted groups in a mixed selection with one confirmation', async () => {
  calls.checkAccessEligibility
    .mockResolvedValueOnce({ eligible: true, reason: null })
    .mockResolvedValueOnce({ eligible: false, reason: 'managed_access_unavailable' })
    .mockResolvedValueOnce({ eligible: true, reason: null });
  const { user } = await reviewTwo();
  await user.click(screen.getByRole('button', { name: 'Изменить выбор' }));
  await user.click(await screen.findByRole('checkbox', { name: 'HR' }));
  await user.click(screen.getByRole('button', { name: 'Проверить выбор' }));
  await user.click(screen.getByRole('button', { name: 'Запросить доступы: 3' }));
  await screen.findByText('Результат отправки');
  expect(calls.checkAccessEligibility).toHaveBeenCalledTimes(3);
  expect(calls.runTemplate).toHaveBeenCalledTimes(2);
  for (const index of [0, 2]) {
    expect(calls.runTemplate).toHaveBeenCalledWith(
      'access-grant',
      expect.objectContaining({ group_id: groups[index]?.id }),
      7,
    );
  }
  expect(screen.getAllByText(/Заявка на запуск принята/)).toHaveLength(2);
  expect(screen.getByText(/Не отправлено/)).toBeVisible();
});

it('keeps the original account and source of each selection when switching directories', async () => {
  const second = {
    ...account,
    id: '44444444-4444-4444-8444-444444444444',
    source_name: 'Second directory',
    source_id: '55555555-5555-4555-8555-555555555555',
  };
  const [firstGroup, otherGroup] = groups;
  if (!firstGroup || !otherGroup) throw new Error('Missing groups');
  calls.listSourceGroups.mockImplementation((name: string) =>
    Promise.resolve({
      items:
        name === account.source_name
          ? [firstGroup]
          : [{ ...otherGroup, source_name: second.source_name, source_id: second.source_id }],
      total: 1,
    }),
  );
  const user = userEvent.setup();
  renderWithProviders(
    <PersonGrantDialog person={{ ...person, accounts: [account, second] }} onClose={vi.fn()} />,
  );
  for (const [source, group] of [
    [account.source_name, 'Design'],
    [second.source_name, 'Finance'],
  ] as const) {
    await user.click(await screen.findByRole('combobox'));
    await user.click(await screen.findByRole('option', { name: new RegExp(source) }));
    await user.click(await screen.findByRole('checkbox', { name: group }));
  }
  await user.click(screen.getByRole('button', { name: '+7 дней' }));
  await user.click(screen.getByRole('button', { name: 'Проверить выбор' }));
  await user.click(screen.getByRole('button', { name: 'Запросить доступы: 2' }));
  await screen.findByText('Результат отправки');
  expect(calls.runTemplate).toHaveBeenCalledTimes(2);
  for (const [a, g] of [
    [account, firstGroup],
    [second, otherGroup],
  ] as const) {
    expect(calls.runTemplate).toHaveBeenCalledWith(
      'access-grant',
      expect.objectContaining({
        person_id: person.id,
        account_id: a.id,
        group_id: g.id,
      }),
      7,
    );
  }
});

it('requires a published system process and matching revision', async () => {
  calls.getRunForm.mockResolvedValue({ state: 'ready', revision: 8, schema });
  renderWithProviders(<PersonGrantDialog person={person} onClose={vi.fn()} />);
  await screen.findByRole('alert');
  expect(calls.listSourceGroups).not.toHaveBeenCalled();
  expect(calls.runTemplate).not.toHaveBeenCalled();
});

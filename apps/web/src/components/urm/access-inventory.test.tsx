import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api, type AccessGrant } from '@/api';
import { renderPeople } from '@/test/people-render';
import { MANAGED_GRANT, OBSERVED_ACCESS } from '@/test/access-fixtures';
import { AccessInventory, AccessEntryRow } from './access-inventory';

const rights = vi.hoisted(() => new Set(['access.read', 'access.manage', 'people.read']));
const launch = vi.hoisted(() => vi.fn());
vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({ can: (permission: string) => rights.has(permission) }),
}));
vi.mock('./process-launch-dialog', () => ({
  ProcessLaunchDialog: (props: { context: unknown }) => {
    launch(props.context);
    return <div role="dialog">Launch form</div>;
  },
}));

beforeEach(() => {
  vi.restoreAllMocks();
  launch.mockClear();
  rights.clear();
  for (const right of ['access.read', 'access.manage', 'people.read']) rights.add(right);
  vi.spyOn(api, 'listGrantNotices').mockResolvedValue({ items: [] });
});

afterEach(() => vi.unstubAllGlobals());

const LAUNCH_ENTRY = {
  ...OBSERVED_ACCESS,
  account_id: '550e8400-e29b-41d4-a716-446655440011',
  group_id: '550e8400-e29b-41d4-a716-446655440012',
};

describe('unified access inventory', () => {
  it('confirms the selected page once and reports refused and uncertain results separately', async () => {
    rights.add('runs.start');
    const items = ['Design', 'Finance', 'Ops'].map((group_name, index) => ({
      ...LAUNCH_ENTRY,
      id: group_name,
      group_name,
      group_id: `550e8400-e29b-41d4-a716-44665544001${String(index)}`,
    }));
    const inventory = vi
      .spyOn(api, 'listAccess')
      .mockResolvedValueOnce({
        items,
        total: 40,
        limit: 25,
        offset: 0,
        sources: [],
      })
      .mockRejectedValue(new Error('refresh failed'));
    vi.spyOn(api, 'listTemplates').mockResolvedValue([
      {
        name: 'access-remove-observed',
        display_title: 'Remove',
        is_system: true,
        category: 'access',
        revision: 3,
        published: true,
        updated_at: '2026-10-08T00:00:00Z',
      },
    ]);
    vi.spyOn(api, 'checkAccessEligibility')
      .mockResolvedValueOnce({ eligible: true, reason: null })
      .mockResolvedValueOnce({ eligible: false, reason: 'target_unavailable' })
      .mockResolvedValue({ eligible: true, reason: null });
    vi.spyOn(api, 'preflightTemplate').mockResolvedValue({ valid: true, issues: [] });
    const submit = vi
      .spyOn(api, 'runTemplate')
      .mockRejectedValueOnce(new Error('network'))
      .mockResolvedValue({ id: 'accepted' } as Awaited<ReturnType<typeof api.runTemplate>>);
    renderPeople(<AccessInventory personId="person" search={{}} onSearchChange={vi.fn()} />, {
      withSession: false,
    });
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать все на странице' }));
    await userEvent.click(screen.getByRole('button', { name: 'Отозвать доступ' }));
    expect(submit).not.toHaveBeenCalled();
    await userEvent.dblClick(screen.getByRole('button', { name: 'Отозвать доступ (3)' }));
    await screen.findByText('Заявка отправлена');
    expect(screen.getByText(/Ответ не получен/)).toBeVisible();
    expect(screen.getByText(/Не отправлено/)).toBeVisible();
    expect(inventory).toHaveBeenCalledTimes(1);
    await userEvent.click(screen.getByText('Закрыть'));
    expect(inventory).toHaveBeenCalledTimes(2);
    expect(submit.mock.calls.map(([, input]) => input.group_id)).toEqual([
      items[0]?.group_id,
      items[2]?.group_id,
    ]);
  });
  it.each([
    ['access-revoke', true, true],
    ['access-remove-observed', false, true],
    ['access-renew', true, false],
    ['access-adopt', false, false],
  ] as const)('confirms the exact group before invoking %s', async (name, existing, revoke) => {
    rights.add('runs.start');
    const entry = { ...LAUNCH_ENTRY, grant: existing ? MANAGED_GRANT : null };
    vi.spyOn(api, 'listTemplates').mockResolvedValue([
      {
        name,
        display_title: name,
        is_system: true,
        category: 'access',
        revision: 3,
        published: true,
        updated_at: '2026-10-08T00:00:00Z',
      },
    ]);
    vi.spyOn(api, 'checkAccessEligibility').mockResolvedValue({ eligible: true, reason: null });
    vi.spyOn(api, 'preflightTemplate').mockResolvedValue({ valid: true, issues: [] });
    const run = vi
      .spyOn(api, 'runTemplate')
      .mockResolvedValue({ id: 'accepted' } as Awaited<ReturnType<typeof api.runTemplate>>);
    renderPeople(<AccessEntryRow entry={entry} showPerson={false} onLaunch={vi.fn()} />, {
      withSession: false,
    });
    const title = revoke ? 'Отозвать доступ' : 'Задать срок';
    await userEvent.click(screen.getByRole('button', { name: `${title}: Developers` }));
    expect(screen.getByRole('dialog')).toHaveTextContent('Developers');
    if (!revoke) await userEvent.click(screen.getByRole('button', { name: /^\+7/ }));
    expect(run).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: title }));
    await screen.findByText(/Заявка отправлена/);
    expect(run).toHaveBeenCalledExactlyOnceWith(
      name,
      {
        person_id: entry.person_id,
        ...(existing
          ? { grant_id: MANAGED_GRANT.id }
          : { account_id: entry.account_id, group_id: entry.group_id, accept_management: true }),
        ...(!revoke ? { expires_at: expect.stringMatching(/T.*Z$/) as unknown } : {}),
      },
      3,
    );
  });
  it('requests the selected primary status and resets the page', async () => {
    const filters = '{"status":{"values":["present"]}}';
    const list = vi.spyOn(api, 'listAccess').mockResolvedValue({
      items: [],
      total: 0,
      limit: 25,
      offset: 25,
      sources: [],
    });
    const onSearchChange = vi.fn();
    renderPeople(
      <AccessInventory
        personId="person"
        search={{ page: 2, filters }}
        onSearchChange={onSearchChange}
      />,
      { withSession: false },
    );
    await screen.findByRole('button', { name: 'Фильтр: Статус' });
    expect(list).toHaveBeenCalledWith(expect.objectContaining({ filters, offset: 25 }));
    await userEvent.click(screen.getByRole('button', { name: 'Фильтр: Статус' }));
    expect(screen.getByRole('checkbox', { name: 'Есть доступ' })).toBeChecked();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Нет доступа' }));
    await userEvent.click(screen.getByRole('button', { name: 'Применить' }));
    expect(onSearchChange).toHaveBeenCalledWith({
      page: undefined,
      filters: '{"status":{"values":["absent","present"]}}',
    });
  });

  it('sends server filters without filtering the returned page again', async () => {
    const filters = '{"access":{"text":"server-match"}}';
    const list = vi.spyOn(api, 'listAccess').mockResolvedValue({
      items: [OBSERVED_ACCESS],
      total: 1,
      limit: 25,
      offset: 25,
      sources: [],
    });
    renderPeople(
      <AccessInventory personId="person" search={{ page: 2, filters }} onSearchChange={vi.fn()} />,
      { withSession: false },
    );
    expect(await screen.findByText('Developers')).toBeVisible();
    expect(list).toHaveBeenCalledWith(expect.objectContaining({ filters, offset: 25 }));
  });

  it('shows missing saved notice policy without hiding grant history', async () => {
    renderPeople(
      <AccessEntryRow
        entry={{ ...OBSERVED_ACCESS, grant: { ...MANAGED_GRANT, notice_policy: null } }}
        showPerson={false}
      />,
      { withSession: false },
    );
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: Developers' }));
    await userEvent.click(screen.getByText('Напоминания об истечении'));
    expect(screen.getByText('Сохранённая политика уведомлений отсутствует.')).toBeVisible();
    expect(await screen.findByText('Доставка писем')).toBeVisible();
  });
  it.each(['account', 'group'] as const)(
    'opens the shared picker with the %s registry identity',
    async (kind) => {
      rights.add('runs.start');
      const entry = LAUNCH_ENTRY;
      vi.spyOn(api, 'listAccess').mockResolvedValue({
        items: [entry],
        total: 1,
        limit: 25,
        offset: 0,
        sources: [],
      });
      const choices = vi.spyOn(api, 'listTemplates').mockResolvedValue([
        {
          name: 'published',
          display_title: 'Published',
          is_system: false,
          category: 'access',
          revision: 1,
          published: true,
          updated_at: '2026-10-08T00:00:00Z',
        },
      ]);
      renderPeople(<AccessInventory personId="person" search={{}} onSearchChange={vi.fn()} />, {
        withSession: false,
      });
      if (kind === 'account') {
        await userEvent.click(
          await screen.findByRole('button', { name: 'Процесс для учётной записи' }),
        );
      } else {
        await userEvent.click(await screen.findByRole('button', { name: 'Действия: Developers' }));
        await userEvent.click(await screen.findByRole('menuitem', { name: 'Процесс для группы' }));
      }
      await userEvent.click(await screen.findByRole('button', { name: 'Published published' }));
      expect(choices).toHaveBeenCalledWith({ published_only: true });
      expect(launch).toHaveBeenLastCalledWith({
        kind,
        id: kind === 'account' ? entry.account_id : entry.group_id,
        label: kind === 'account' ? entry.account_name : entry.group_name,
      });
    },
  );

  it.each([
    { account_external_id: '' },
    { group_external_id: '' },
    { management_available: false },
    { account_id: '' },
    { group_id: '' },
    { group_id: '00000000-0000-0000-0000-000000000000' },
  ])('refuses context launch for unavailable identity or capability %#', async (changes) => {
    rights.add('runs.start');
    vi.spyOn(api, 'listAccess').mockResolvedValue({
      items: [{ ...LAUNCH_ENTRY, ...changes }],
      total: 1,
      limit: 25,
      offset: 0,
      sources: [],
    });
    const choices = vi.spyOn(api, 'listTemplates');
    renderPeople(<AccessInventory personId="person" search={{}} onSearchChange={vi.fn()} />, {
      withSession: false,
    });
    expect(await screen.findByText('Есть доступ')).toBeVisible();
    expect(screen.queryByRole('button', { name: /^Процесс для/ })).not.toBeInTheDocument();
    expect(choices).not.toHaveBeenCalled();
  });

  it('does not offer launch without runs.start', async () => {
    vi.spyOn(api, 'listAccess').mockResolvedValue({
      items: [LAUNCH_ENTRY],
      total: 1,
      limit: 25,
      offset: 0,
      sources: [],
    });
    const choices = vi.spyOn(api, 'listTemplates');
    renderPeople(<AccessInventory personId="person" search={{}} onSearchChange={vi.fn()} />, {
      withSession: false,
    });
    expect(await screen.findByText('Есть доступ')).toBeVisible();
    expect(screen.queryByRole('button', { name: /^Процесс для/ })).not.toBeInTheDocument();
    expect(choices).not.toHaveBeenCalled();
  });
  it('shows immutable identities and locators for a read-only membership', async () => {
    const entry = {
      ...OBSERVED_ACCESS,
      management_available: false,
    };
    renderPeople(<AccessEntryRow entry={entry} showPerson={false} />, { withSession: false });
    expect(screen.getByText('Есть доступ')).toBeVisible();
    expect(screen.queryByText('Только чтение')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /^Действия:/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Взять под управление' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: Developers' }));
    expect(screen.getByText('Только чтение')).toBeVisible();
    await userEvent.click(screen.getByText('Технические сведения'));
    expect(screen.getByText('Locator DN: uid=a.example,ou=People,dc=example,dc=org')).toBeVisible();
    expect(screen.getByText('Locator DN: cn=developers,ou=Groups,dc=example,dc=org')).toBeVisible();
    expect(screen.getByText('550e8400-e29b-41d4-a716-446655440001')).toBeVisible();
    expect(screen.getByText('550e8400-e29b-41d4-a716-446655440002')).toBeVisible();
  });
  it('shows observed access without implying a managed or indefinite grant', async () => {
    renderPeople(<AccessEntryRow entry={OBSERVED_ACCESS} showPerson={false} />, {
      withSession: false,
    });
    expect(screen.getByText('Есть доступ')).toBeVisible();
    expect(screen.queryByText('Срок неизвестен')).not.toBeInTheDocument();
    expect(screen.queryByText('бессрочно')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: Developers' }));
    expect(screen.queryByText('Только наблюдение')).not.toBeInTheDocument();
    expect(screen.queryByText('Срок')).not.toBeInTheDocument();
  });
  it.each([
    { expires_at: null, label: 'бессрочно' },
    { expires_at: '2027-01-21T15:00:00Z', label: /^до / },
  ])('shows the optional term directly for $expires_at', ({ expires_at, label }) => {
    renderPeople(
      <AccessEntryRow
        entry={{ ...OBSERVED_ACCESS, grant: { ...MANAGED_GRANT, expires_at } }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.getByText('Срок')).toBeVisible();
    expect(screen.getByText(label)).toBeVisible();
  });
  it('shows the deadline for expired access', () => {
    renderPeople(
      <AccessEntryRow
        entry={{
          ...OBSERVED_ACCESS,
          grant: { ...MANAGED_GRANT, state: 'expired', expires_at: '2026-10-01T15:00:00Z' },
        }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.getByText('истёк')).toBeVisible();
    expect(screen.getByText('Срок')).toBeVisible();
  });
  it('uses a readable locator label while retaining the immutable target in details', async () => {
    const entry = {
      ...OBSERVED_ACCESS,
      group_external_id: '550e8400-e29b-41d4-a716-446655440002',
      group_name: 'admins',
      group_locator_dn: 'cn=admins,ou=Group,dc=example,dc=org',
    };
    renderPeople(<AccessEntryRow entry={entry} showPerson={false} />, { withSession: false });
    expect(screen.getByRole('heading', { name: 'admins' })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: admins' }));
    await userEvent.click(screen.getByText('Технические сведения'));
    expect(screen.getByText(entry.group_external_id)).toBeVisible();
    expect(screen.getByText(`Locator DN: ${entry.group_locator_dn}`)).toBeVisible();
  });
  it.each<{ changes: Partial<AccessGrant>; label: string }>([
    {
      changes: { apply_state: 'failed', ownership: 'unknown', apply_error: 'fixture failure' },
      label: 'Ошибка выдачи',
    },
    { changes: { apply_state: 'pending', ownership: 'unknown' }, label: 'Ожидает записи' },
    {
      changes: { state: 'revoked', revoked_at: '2026-10-03T10:00:00Z', revoke_reason: 'manual' },
      label: 'Ожидает отзыва',
    },
    {
      changes: {
        state: 'revoked',
        revoked_at: '2026-10-03T10:00:00Z',
        revoke_reason: 'manual',
        remove_error: 'fixture removal failure',
      },
      label: 'Ошибка отзыва',
    },
  ])('keeps $label visible while technical history is collapsed', ({ changes, label }) => {
    renderPeople(
      <AccessEntryRow
        entry={{ ...OBSERVED_ACCESS, grant: { ...MANAGED_GRANT, ...changes } }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.getByText(label)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Подробности: Developers' })).toHaveAttribute(
      'aria-expanded',
      'false',
    );
  });
  it('retains effect diagnostics in the expanded details', async () => {
    renderPeople(
      <AccessEntryRow
        entry={{
          ...OBSERVED_ACCESS,
          grant: {
            ...MANAGED_GRANT,
            apply_state: 'failed',
            apply_error: 'fixture directory error',
          },
        }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.queryByText('fixture directory error')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: Developers' }));
    expect(screen.getByText('fixture directory error')).toBeVisible();
  });
  it('keeps directory identifiers and repeated context out of the compact presentation', async () => {
    const entry = {
      ...OBSERVED_ACCESS,
      group_name: 'cloud',
      group_external_id: '550e8400-e29b-41d4-a716-446655440002',
      group_locator_dn: 'cn=cloud,ou=Group,dc=example,dc=org',
    };
    renderPeople(<AccessEntryRow entry={entry} showPerson={false} />, {
      withSession: false,
    });
    expect(screen.getByRole('heading', { name: 'cloud' })).toBeVisible();
    expect(screen.queryByText(entry.account_name)).not.toBeInTheDocument();
    expect(screen.queryByText(/Проверено:/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Взять под управление' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: cloud' }));
    expect(screen.getByText(/Проверено:/)).toBeVisible();
    expect(screen.getByText(entry.group_external_id)).not.toBeVisible();
    await userEvent.click(screen.getByText('Технические сведения'));
    expect(screen.getByText(entry.group_external_id)).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Действия: cloud' })).not.toBeInTheDocument();
  });
  it('shows all eighteen observed memberships when there are no URM grants', async () => {
    const entries = Array.from({ length: 18 }, (_, index) => ({
      ...OBSERVED_ACCESS,
      id: `entry-${String(index)}`,
      group_id: `group-${String(index)}`,
      group_name: `Team ${String(index)}`,
    }));
    vi.spyOn(api, 'listAccess').mockResolvedValue({
      items: entries,
      total: 18,
      limit: 25,
      offset: 0,
      sources: [{ id: OBSERVED_ACCESS.source_id, name: 'LDAP' }],
    });
    renderPeople(<AccessInventory personId="person" search={{}} onSearchChange={vi.fn()} />, {
      withSession: false,
    });
    expect(await screen.findByText('Найдено: 18')).toBeVisible();
    expect(screen.getAllByRole('heading', { level: 4 })).toHaveLength(18);
    expect(screen.queryByText('Срок неизвестен')).not.toBeInTheDocument();
    expect(screen.queryByText('Срок')).not.toBeInTheDocument();
    expect(screen.queryByText('Действующих доступов нет.')).not.toBeInTheDocument();
    expect(screen.queryByText('бессрочно')).not.toBeInTheDocument();
    expect(screen.getByRole('navigation', { name: 'Страницы списка' })).toBeVisible();
    expect(screen.getByText('1–18 из 18')).toBeVisible();
  });
  it('does not fetch the inventory without access.read', () => {
    rights.delete('access.read');
    const list = vi.spyOn(api, 'listAccess');
    renderPeople(<AccessInventory personId="person" search={{}} onSearchChange={vi.fn()} />, {
      withSession: false,
    });
    expect(list).not.toHaveBeenCalled();
  });
  it('submits source-aware search and resets pagination', async () => {
    vi.spyOn(api, 'listAccess').mockResolvedValue({
      items: [],
      total: 0,
      limit: 25,
      offset: 25,
      sources: [],
    });
    const onSearch = vi.fn();
    renderPeople(
      <AccessInventory
        personId="person"
        search={{ page: 2, view: 'all' }}
        onSearchChange={onSearch}
      />,
      { withSession: false },
    );
    await userEvent.type(screen.getByRole('textbox', { name: 'Найти доступ…' }), 'LDAP');
    await userEvent.click(screen.getByRole('button', { name: 'Поиск' }));
    expect(onSearch).toHaveBeenCalledWith({ page: undefined, view: 'all', q: 'LDAP' });
    expect(screen.queryByRole('navigation', { name: 'Страницы списка' })).not.toBeInTheDocument();
  });
  it('keeps a recorded assignment separate from source confirmation and exposes history', async () => {
    renderPeople(
      <AccessEntryRow
        entry={{
          ...OBSERVED_ACCESS,
          active_grant_count: 1,
          grant: { ...MANAGED_GRANT, applied_at: '2026-10-03T10:00:00Z' },
        }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.getByText('Не проверено после изменения')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Продлить' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByLabelText('Подробности: Developers'));
    expect(screen.getByText('Назначение создано')).toBeVisible();
  });
  it('keeps observed and conflicting assignments read-only even with access.manage', () => {
    const { unmount } = renderPeople(
      <AccessEntryRow entry={OBSERVED_ACCESS} showPerson={false} />,
      { withSession: false },
    );
    expect(screen.queryByRole('button', { name: /^Действия:/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Удалить из группы' })).not.toBeInTheDocument();
    unmount();
    renderPeople(
      <AccessEntryRow
        entry={{ ...OBSERVED_ACCESS, active_grant_count: 2, grant: MANAGED_GRANT }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.queryByRole('button', { name: /^Действия:/ })).not.toBeInTheDocument();
    expect(screen.getByText('Конфликт: 2 назначений URM.')).toBeVisible();
  });
  it('does not label an unconfirmed write as running or successful and keeps retry blocking visible', () => {
    renderPeople(
      <AccessEntryRow
        entry={{
          ...OBSERVED_ACCESS,
          grant: { ...MANAGED_GRANT, apply_state: 'pending', write_in_flight: true },
        }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.getByText('Результат не подтверждён')).toBeVisible();
    expect(screen.getByText('Повтор заблокирован. Проверьте результат в системе.')).toBeVisible();
    expect(screen.queryByText('Есть доступ')).not.toBeInTheDocument();
    expect(screen.queryByText('Ожидает записи')).not.toBeInTheDocument();
  });
  it('explains the actual read-only reason without suggesting source writes fix unsupported groups', async () => {
    renderPeople(
      <AccessEntryRow
        entry={{
          ...OBSERVED_ACCESS,
          management_available: false,
          management_unavailable_reason:
            'the group is a POSIX group; URM reads its membership read-only',
        }}
        showPerson={false}
      />,
      { withSession: false },
    );
    expect(screen.queryByText('Только чтение')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: Developers' }));
    expect(screen.getByText('Только чтение')).toBeVisible();
    expect(
      screen.getByText(
        'Эта группа POSIX доступна только для просмотра. Измените состав в каталоге.',
      ),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Удалить из группы' })).not.toBeInTheDocument();
  });
  it('does not link a person without people.read', () => {
    rights.delete('people.read');
    renderPeople(<AccessEntryRow entry={OBSERVED_ACCESS} showPerson />, { withSession: false });
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
  });
});

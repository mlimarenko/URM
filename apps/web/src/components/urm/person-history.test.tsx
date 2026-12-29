import { screen, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { api, type AccessGrant, type AuditEvent } from '@/api';
import { MANAGED_GRANT } from '@/test/access-fixtures';
import { renderPeople } from '@/test/people-render';
import { PersonHistory } from './person-history';

const rights = vi.hoisted(() => new Set(['access.read', 'audit.read']));
vi.mock('@tanstack/react-router', async () =>
  (await import('@/test/mocks')).createRouterMock({ pathname: '/people/person' }),
);
vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({ can: (permission: string) => rights.has(permission) }),
}));

const PERSON_ID = '11111111-1111-4111-8111-111111111111';
const GRANT_FAILED = '22222222-2222-4222-8222-222222222222';
const GRANT_REMOVED = '33333333-3333-4333-8333-333333333333';
const grantFailed: AccessGrant = {
  ...MANAGED_GRANT,
  id: GRANT_FAILED,
  person_id: PERSON_ID,
  // The lifecycle is still active; the directory write is what failed.
  state: 'active',
  apply_state: 'failed',
  applied_at: null,
  apply_error: 'directory refused',
  granted_at: '2026-10-02T12:00:00Z',
  granted_by: { id: 'principal-1', subject: 'admin@example', display_name: 'Анна Админ' },
  revoked_at: null,
  revoke_reason: null,
  membership_removed_at: null,
};

const grantRemoved: AccessGrant = {
  ...MANAGED_GRANT,
  id: GRANT_REMOVED,
  person_id: PERSON_ID,
  state: 'revoked',
  apply_state: 'applied',
  applied_at: '2026-10-01T12:05:00Z',
  granted_at: '2026-10-01T12:00:00Z',
  granted_by: null,
  revoked_at: '2026-10-03T12:00:00Z',
  revoke_reason: 'manual',
  membership_removed_at: '2026-10-03T13:00:00Z',
};

const events: AuditEvent[] = [
  {
    id: 'event-person-retire',
    action: 'person.retire',
    target: PERSON_ID,
    occurred_at: '2026-10-04T12:00:00Z',
    actor: null,
  },
  {
    id: 'event-revoke',
    action: 'access.grant.revoke',
    target: GRANT_REMOVED,
    grant_id: GRANT_REMOVED,
    run_id: '44444444-4444-4444-8444-444444444444',
    occurred_at: '2026-10-05T12:00:00Z',
    actor: { subject: 'hr', display_name: 'Ирина HR' },
  },
  {
    id: 'event-grant',
    action: 'access.grant.create',
    target: GRANT_FAILED,
    grant_id: GRANT_FAILED,
    occurred_at: '2026-10-06T12:00:00Z',
    actor: { subject: 'admin@example', display_name: 'Анна Админ' },
  },
];

beforeEach(() => {
  vi.restoreAllMocks();
  rights.clear();
  for (const right of ['people.read', 'access.read', 'audit.read']) rights.add(right);
  vi.spyOn(api, 'listGrants').mockResolvedValue([grantFailed, grantRemoved]);
  vi.spyOn(api, 'listAuditEvents').mockResolvedValue({ items: events, total: events.length });
});

describe('person history', () => {
  it('shows the group and login instead of Keycloak paths for revoked grants', async () => {
    vi.mocked(api.listGrants).mockResolvedValue([
      {
        ...grantRemoved,
        group_name: 'Design',
        account_login: 'alice',
        group_locator_dn: `groups/${grantRemoved.group_external_id}`,
        account_locator_dn: `users/${grantRemoved.account_id}`,
      },
    ]);
    renderPeople(<PersonHistory personId={PERSON_ID} />, { withSession: false });
    expect(await screen.findByText('Design')).toBeVisible();
    expect(screen.getByText('Учётная запись: alice')).toBeVisible();
    expect(screen.queryByText(/groups\/|users\//)).toBeNull();
    expect(api.listGrants).toHaveBeenCalledTimes(1);
  });

  it('shows grant rows from request, granted_by, apply_state outcome and separate revoke time', async () => {
    renderPeople(<PersonHistory personId={PERSON_ID} personName="Анна Ковалёва" />, {
      withSession: false,
    });
    const panel = await screen.findByRole('region', { name: 'История' });
    const grants = await within(panel).findByRole('group', { name: 'Доступы' });
    expect(within(grants).getAllByRole('row')).toHaveLength(3);

    expect(within(grants).getByText('Ошибка выдачи')).toBeVisible();
    expect(within(grants).getByText('удалено из каталога')).toBeVisible();
    // `state: active` must not be presented as a successful directory effect.
    expect(within(grants).queryByText('активен')).toBeNull();

    expect(within(grants).getAllByText('Анна Ковалёва').length).toBeGreaterThan(0);
    expect(within(grants).getAllByText('developers').length).toBeGreaterThan(0);
    expect(within(grants).getAllByText('LDAP').length).toBeGreaterThan(0);
    expect(within(grants).getByText('Анна Админ')).toBeVisible();
    expect(within(grants).queryByText('cn=developers,ou=Groups,dc=example,dc=org')).toBeNull();
    expect(within(grants).queryByText('uid=a.example,ou=People,dc=example,dc=org')).toBeNull();
    expect(within(grants).getAllByText('Неизвестно').length).toBeGreaterThan(0);

    const removedRow = within(grants)
      .getAllByRole('row')
      .find((row) => within(row).queryByText('удалено из каталога'));
    if (!removedRow) throw new Error('Removed grant row missing');
    expect(within(removedRow).queryByText('Анна Админ')).toBeNull();
    expect(removedRow.querySelector('time[datetime="2026-10-03T12:00:00Z"]')).not.toBeNull();

    expect(api.listAuditEvents).toHaveBeenCalledTimes(1);
    expect(api.listAuditEvents).toHaveBeenCalledWith({
      person_id: PERSON_ID,
      limit: 200,
      offset: 0,
    });
  });

  it('shows grant and revoke actors separately and links the confirmed run', async () => {
    rights.add('runs.read');
    renderPeople(<PersonHistory personId={PERSON_ID} personName="Анна Ковалёва" />, {
      withSession: false,
    });
    const eventsSection = await screen.findByRole('region', {
      name: 'События · Пользователь: Анна Ковалёва',
    });
    const table = await within(eventsSection).findByRole('group', {
      name: 'События · Пользователь: Анна Ковалёва',
    });
    expect(await within(table).findByText('Увольнение')).toBeVisible();
    expect(within(table).getByText('Неизвестно')).toBeVisible();
    const revoke = within(table).getByText('Назначение отозвано').closest('tr');
    const create = within(table).getByText('Назначение создано').closest('tr');
    expect(revoke).toHaveTextContent('Ирина HR');
    expect(revoke).toHaveTextContent('developers');
    expect(create).toHaveTextContent('Анна Админ');
    expect(within(table).getByRole('link', { name: 'Открыть запуск' })).toBeVisible();
    expect(within(table).getAllByRole('row')).toHaveLength(4);
    expect(api.listAuditEvents).toHaveBeenCalledTimes(1);
  });

  it('does not expose run links without runs.read', async () => {
    renderPeople(<PersonHistory personId={PERSON_ID} />, { withSession: false });
    await screen.findByText('Назначение отозвано');
    expect(screen.queryByRole('link', { name: 'Открыть запуск' })).toBeNull();
  });

  it('shows grants with access.read even when audit.read is absent', async () => {
    rights.delete('audit.read');
    renderPeople(<PersonHistory personId={PERSON_ID} personName="Анна Ковалёва" />, {
      withSession: false,
    });
    const panel = await screen.findByRole('region', { name: 'История' });
    expect(await within(panel).findByRole('group', { name: 'Доступы' })).toBeVisible();
    expect(within(panel).queryByText(/События ·/)).toBeNull();
    expect(api.listAuditEvents).not.toHaveBeenCalled();
  });

  it('names the missing access permission without calling either API', () => {
    rights.clear();
    rights.add('audit.read');
    renderPeople(<PersonHistory personId={PERSON_ID} personName="Анна Ковалёва" />, {
      withSession: false,
    });
    expect(screen.getByText('Недостаточно прав')).toBeVisible();
    expect(screen.getByText('access.read')).toBeVisible();
    expect(api.listGrants).not.toHaveBeenCalled();
    expect(api.listAuditEvents).not.toHaveBeenCalled();
  });

  it('reports a partial person-event window instead of presenting it as complete', async () => {
    vi.spyOn(api, 'listAuditEvents').mockResolvedValue({
      items: events.slice(0, 1),
      total: 201,
    });
    renderPeople(<PersonHistory personId={PERSON_ID} personName="Анна Ковалёва" />, {
      withSession: false,
    });
    expect(await screen.findByText('Показана только часть истории.')).toBeVisible();
  });
});

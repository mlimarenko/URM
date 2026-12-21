import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { screen, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { AccessGrantReportItem } from '@/api';
import { NOTICE_POLICY } from '@/test/access-fixtures';
import * as RouteModule from './index';

const grant: AccessGrantReportItem = {
  id: 'grant-1',
  person_id: 'person',
  person_name: 'Alex Example',
  account_id: 'account',
  account_external_id: '550e8400-e29b-41d4-a716-446655440001',
  account_locator_dn: 'uid=a.example',
  login: 'a.example',
  group_id: 'group',
  group_external_id: '550e8400-e29b-41d4-a716-446655440002',
  group_locator_dn: 'cn=developers',
  source_id: 'source',
  source_name: 'LDAP',
  granted_at: '2026-09-20T12:00:00Z',
  expires_at: '2026-10-01T12:00:00Z',
  notice_policy: NOTICE_POLICY,
  state: 'approaching',
  apply_state: 'applied',
  applied_at: null,
  apply_error: null,
  revoked_at: null,
  revoke_reason: null,
  membership_removed_at: null,
  remove_error: null,
};

vi.mock('@tanstack/react-router', () => createRouterMock({ pathname: '/', search: {} }));
vi.mock('@/components/urm/app-shell', () => appShellMock);
vi.mock('@/hooks/use-session', async () => {
  const module = await import('@/test/test-doubles');
  return module.sessionModule;
});
vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    reportDeadAccounts: vi.fn().mockResolvedValue({ items: [], total: 0 }),
    reportAccessGrants: vi.fn(),
    listGrants: vi.fn().mockResolvedValue([]),
    listAuditEvents: vi.fn().mockResolvedValue({ items: [], total: 0 }),
    listRuns: vi.fn().mockResolvedValue({ items: [], total: 0, limit: 40, offset: 0 }),
    getPerson: vi.fn().mockResolvedValue({
      id: 'person',
      display_name: 'Alex Example',
      primary_source_id: 'source',
      primary_source_name: 'LDAP',
      created_at: '2026-09-01T00:00:00Z',
      accounts: [],
      retirement: null,
    }),
  }),
);

describe('overview grant risk card', () => {
  beforeEach(async () => {
    const { api } = await import('@/api');
    vi.mocked(api.listGrants).mockResolvedValue([]);
    vi.mocked(api.listAuditEvents).mockResolvedValue({ items: [], total: 0 });
    vi.mocked(api.reportAccessGrants).mockImplementation((query) =>
      Promise.resolve(
        query.state === 'approaching' ? { items: [grant], total: 1 } : { items: [], total: 0 },
      ),
    );
  });

  it('renders the notice policy summary for the risky grant', async () => {
    renderRoutePage(RouteModule);
    expect(await screen.findByText('Почта: этапов — 2')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Открыть доступы человека' })).toHaveAttribute(
      'href',
      '/people/$id',
    );
    expect(screen.queryByText('Принять меры')).not.toBeInTheDocument();
  });

  it('shows the at-risk person history from canonical grants and person events', async () => {
    const { api } = await import('@/api');
    vi.mocked(api.listGrants).mockResolvedValue([
      {
        id: 'grant-1',
        person_id: grant.person_id,
        account_id: grant.account_id,
        account_locator_dn: grant.account_locator_dn,
        group_id: grant.group_id,
        group_external_id: grant.group_external_id,
        group_locator_dn: grant.group_locator_dn,
        source_id: grant.source_id,
        source_name: grant.source_name,
        source_allows_writes: true,
        ownership: 'urm',
        write_in_flight: false,
        granted_at: '2026-09-20T12:00:00Z',
        granted_by: { id: 'principal', subject: 'admin', display_name: 'Анна Админ' },
        expires_at: '2026-10-01T12:00:00Z',
        notice_policy: NOTICE_POLICY,
        state: 'active',
        apply_state: 'applied',
        applied_at: '2026-09-20T12:05:00Z',
        apply_error: null,
        revoked_at: null,
        revoke_reason: null,
        membership_removed_at: null,
        remove_error: null,
      },
    ]);
    vi.mocked(api.listAuditEvents).mockResolvedValue({
      items: [
        {
          id: 'event-person',
          action: 'person.retire',
          target: grant.person_id,
          occurred_at: '2026-10-04T12:00:00Z',
          actor: null,
        },
      ],
      total: 1,
    });
    renderRoutePage(RouteModule);
    const history = await screen.findByRole('region', { name: 'История' });
    expect(await within(history).findByText('Анна Админ')).toBeVisible();
    expect(await within(history).findByText('Увольнение')).toBeVisible();
    expect(api.listAuditEvents).toHaveBeenCalledTimes(1);
  });

  it('renders a risk without exposing directory locators', async () => {
    const { api } = await import('@/api');
    vi.mocked(api.reportAccessGrants).mockImplementation((query) =>
      Promise.resolve(
        query.state === 'approaching'
          ? {
              items: [grant],
              total: 1,
            }
          : { items: [], total: 0 },
      ),
    );
    renderRoutePage(RouteModule);
    expect(await screen.findByText('Почта: этапов — 2')).toBeVisible();
    expect(screen.queryByText('null')).not.toBeInTheDocument();
    expect(screen.queryByText('cn=developers')).not.toBeInTheDocument();
  });

  it('keeps a risky grant visible when its saved notice policy is missing', async () => {
    const { api } = await import('@/api');
    const missingPolicy: AccessGrantReportItem = {
      ...grant,
      state: 'overdue',
      notice_policy: null,
    };
    vi.mocked(api.reportAccessGrants).mockImplementation((query) =>
      Promise.resolve(
        query.state === 'overdue' ? { items: [missingPolicy], total: 1 } : { items: [], total: 0 },
      ),
    );
    renderRoutePage(RouteModule);
    expect(await screen.findByText('Сохранённая политика уведомлений отсутствует.')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Открыть доступы человека' })).toBeVisible();
    expect(screen.queryByText('Почта: этапов — 2')).not.toBeInTheDocument();
  });

  it('names the report destination instead of implying an immediate account mutation', async () => {
    const { api } = await import('@/api');
    vi.mocked(api.reportAccessGrants).mockResolvedValue({ items: [], total: 0 });
    vi.mocked(api.reportDeadAccounts).mockResolvedValue({ items: [], total: 2 });
    renderRoutePage(RouteModule);
    expect(
      await screen.findByRole('link', { name: 'Открыть отчёт по учётным записям' }),
    ).toHaveAttribute('href', '/reports');
  });

  it('keeps the recent activity preview free of column controls and filters', async () => {
    const { api } = await import('@/api');
    vi.mocked(api.listRuns).mockResolvedValue({
      items: [
        {
          id: 'run-one',
          template_name: 'Join the team',
          template_revision: 3,
          workflow_type: 'onboarding',
          source_name: 'Directory',
          source_id: 'source-one',
          status: 'succeeded',
          started_at: '2026-11-17T09:00:00Z',
          finished_at: '2026-11-17T09:00:17Z',
          error: null,
          is_dry_run: false,
          schedule_id: null,
          cancel_requested_at: null,
          cancel_requested_by: null,
          payload_cleaned_at: null,
          payload_cleanup_available: false,
          payload_cleanup_unavailable_reason: null,
          temporal_run_id: 'temporal-run',
          temporal_workflow_id: 'temporal-workflow',
          template_run_request_id: null,
        },
      ],
      total: 1,
    });
    renderRoutePage(RouteModule);
    const preview = await screen.findByRole('group', { name: 'Событие' });
    expect(await within(preview).findAllByRole('row')).toHaveLength(2);
    // The feed is a recent slice, not a registry: it must not offer filters or paging.
    expect(within(preview).queryByRole('searchbox')).not.toBeInTheDocument();
    expect(within(preview).queryByRole('combobox')).not.toBeInTheDocument();
    expect(within(preview).queryByRole('navigation', { name: 'Страницы списка' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Колонки' })).not.toBeInTheDocument();
  });
});

import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import * as RouteModule from './reports';
import { api } from '@/api';
import { translate } from '@/i18n/messages';

const { can, navigate } = vi.hoisted(() => ({ can: vi.fn(() => true), navigate: vi.fn() }));

const search: { value: Record<string, unknown> } = vi.hoisted(() => ({ value: {} }));
vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/reports' }),
  createFileRoute: () => (options: unknown) => ({ options, useSearch: () => search.value }),
  useNavigate: () => navigate,
}));
vi.mock('@/components/urm/app-shell', () => appShellMock);
vi.mock('@/hooks/use-session', async () => {
  const module = await import('@/test/test-doubles');
  return { ...module.sessionModule, useSession: () => ({ can }) };
});
vi.mock('@/api', (importOriginal) =>
  createApiMock(importOriginal, {
    reportDeadAccounts: vi.fn().mockResolvedValue({ items: [], total: 0 }),
    listAuditEvents: vi.fn().mockResolvedValue({ items: [], total: 0 }),
    listAccess: vi.fn().mockResolvedValue({ items: [], total: 0, sources: [] }),
  }),
);

describe('report navigation', () => {
  beforeEach(() => {
    can.mockImplementation(() => true);
    search.value = { report: 'inactive' };
    vi.mocked(api.listAccess).mockClear();
    vi.mocked(api.reportDeadAccounts).mockClear();
    navigate.mockClear();
    vi.mocked(api.reportDeadAccounts).mockResolvedValue({ items: [], total: 0 });
  });

  it('sends filters and keeps reset available for an empty server page', async () => {
    const filters = '{"account":{"text":"missing"}}';
    search.value = { report: 'inactive', page: 2, filters };
    renderRoutePage(RouteModule);
    await screen.findByText('Таких учёток нет');
    expect(api.reportDeadAccounts).toHaveBeenCalledWith(
      expect.objectContaining({ filters, offset: 25 }),
    );
    await userEvent.click(screen.getByRole('button', { name: 'Сбросить фильтры' }));
    const resetSearch: RouteModule.ReportsSearch = {
      report: 'inactive',
      filters: undefined,
      page: undefined,
    };
    expect(navigate).toHaveBeenCalledWith({ search: resetSearch });
  });

  it('offers report tasks without linking to a removed standalone section', async () => {
    renderRoutePage(RouteModule);
    const taskGroup = screen.getByRole('group', { name: 'Что проверить' });
    expect(taskGroup.tagName).toBe('FIELDSET');
    expect(taskGroup.querySelector('legend')).toHaveTextContent('Что проверить');
    const panel = screen.getByRole('region', { name: translate('reportsDeadTitle', 'ru') });
    expect(
      screen.getByRole('button', { name: translate('reportsAccessTitle', 'ru') }),
    ).toBeVisible();
    expect(screen.queryByRole('link', { name: /Все доступы и сроки/ })).toBeNull();
    expect(within(panel).getByRole('combobox')).toBeInTheDocument();
    expect(await within(panel).findByText('Таких учёток нет')).toBeInTheDocument();
  });

  it('does not expose the access report to a reader without access.read', async () => {
    can.mockImplementation((...args: unknown[]) => args[0] !== 'access.read');
    renderRoutePage(RouteModule);
    expect(
      screen.queryByRole('button', { name: translate('reportsAccessTitle', 'ru') }),
    ).toBeNull();
    await screen.findByText('Таких учёток нет');
    expect(api.listAccess).not.toHaveBeenCalled();
  });

  it('starts with all access for an access-only reader and makes no audit request', async () => {
    search.value = {};
    can.mockImplementation((...args: unknown[]) => args[0] === 'access.read');
    renderRoutePage(RouteModule);
    expect(
      await screen.findByRole('region', { name: translate('reportsAccessTitle', 'ru') }),
    ).toBeInTheDocument();
    expect(api.listAccess).toHaveBeenCalledWith(expect.objectContaining({ view: 'all' }));
    expect(api.reportDeadAccounts).not.toHaveBeenCalled();
  });

  it('denies a direct inactive report for an access-only reader without requesting its data', () => {
    can.mockImplementation((...args: unknown[]) => args[0] === 'access.read');
    renderRoutePage(RouteModule);
    expect(screen.getByText('Недостаточно прав')).toBeVisible();
    expect(api.reportDeadAccounts).not.toHaveBeenCalled();
    expect(api.listAccess).not.toHaveBeenCalled();
  });

  it('keeps the registry page size chosen in the URL for the access report request', async () => {
    search.value = { report: 'access', pageSize: 50 };
    can.mockImplementation(
      (...args: unknown[]) => args[0] === 'access.read' || args[0] === 'audit.read',
    );
    renderRoutePage(RouteModule);
    expect(
      await screen.findByRole('region', { name: translate('reportsAccessTitle', 'ru') }),
    ).toBeInTheDocument();
    await waitFor(() => {
      expect(api.listAccess).toHaveBeenCalledWith(expect.objectContaining({ limit: 50 }));
    });
  });

  it('keeps directory identifiers available without making every row a technical dump', async () => {
    // The server owns the filter; a returned page is not filtered a second time.
    search.value = { report: 'inactive', filters: '{"account":{"text":"server-match"}}' };
    vi.mocked(api.reportDeadAccounts).mockResolvedValue({
      items: [
        {
          account_id: 'account-one',
          source_id: 'source-ad',
          source_name: 'ad',
          login: 'anna',
          display_name: 'Анна',
          external_id: 'CN=Anna,OU=People,DC=example,DC=org',
          never_logged_in: true,
          last_login_at: null,
          days_inactive: null,
          person_id: null,
          person_name: null,
        },
      ],
      total: 1,
    });
    renderRoutePage(RouteModule);
    expect(await screen.findByText('Анна')).toBeVisible();
    expect(api.reportDeadAccounts).toHaveBeenCalledWith(
      expect.objectContaining({ never_logged_in: false }),
    );
    expect(screen.queryByText('CN=Anna,OU=People,DC=example,DC=org')).toBeNull();
    expect(screen.getByText('anna')).toBeVisible();
    expect(screen.getByText('anna').parentElement).toHaveTextContent('ad');
    expect(screen.getByText('Анна').closest('tr')).toHaveTextContent('не связан');
    expect(screen.getByText(translate('reportsLoginUnknown', 'ru'))).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: Анна' }));
    expect(screen.getByText('CN=Anna,OU=People,DC=example,DC=org')).toBeVisible();
  });

  it('shows a directory sign-in date and credential metrics for a real login', async () => {
    vi.mocked(api.reportDeadAccounts).mockResolvedValue({
      items: [
        {
          account_id: 'account-directory',
          source_id: 'source-ad',
          source_name: 'ad',
          login: 'boris',
          display_name: 'Борис',
          external_id: 'CN=Boris,OU=People,DC=example,DC=org',
          never_logged_in: false,
          last_login_at: '2026-01-15T09:30:00Z',
          days_inactive: 120,
          person_id: 'person-boris',
          person_name: 'Борис Петров',
          password_changed_at: '2025-06-01T00:00:00Z',
          account_expires_at: '2027-02-03T00:00:00Z',
          locked_at: '2026-01-16T00:00:00Z',
          bad_password_count: 3,
          password_must_change: true,
        },
      ],
      total: 1,
    });
    renderRoutePage(RouteModule);
    expect(await screen.findByText(/последний вход 15\.01\.2026/)).toBeVisible();
    expect(screen.queryByText(translate('reportsLoginUnknown', 'ru'))).toBeNull();
    expect(screen.getByText(/требуется смена пароля/)).toBeVisible();
    expect(screen.getByText(/заблокирована 16\.01\.2026/)).toBeVisible();
    expect(screen.queryByText(/пароль сменён 01\.06\.2025/)).toBeNull();
    expect(screen.queryByText(/срок действия 03\.02\.2027/)).toBeNull();
    expect(screen.queryByText(/неверных паролей: 3/)).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Подробности: Борис' }));
    expect(screen.getByText(/пароль сменён 01\.06\.2025/)).toBeVisible();
    expect(screen.getByText(/срок действия 03\.02\.2027/)).toBeVisible();
    expect(screen.getByText(/неверных паролей: 3/)).toBeVisible();
    expect(screen.getByText('Борис')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Карточка: Борис Петров' })).toBeVisible();
  });

  it('keeps linked identity readable without person navigation when people.read is absent', async () => {
    can.mockImplementation((...args: unknown[]) => args[0] !== 'people.read');
    vi.mocked(api.reportDeadAccounts).mockResolvedValue({
      items: [
        {
          account_id: 'linked-account',
          source_id: 'source-ad',
          source_name: 'ad',
          login: 'anna',
          display_name: 'Анна',
          external_id: 'CN=Anna,DC=example,DC=org',
          never_logged_in: false,
          last_login_at: null,
          days_inactive: null,
          person_id: 'person-anna',
          person_name: 'Анна Петрова',
        },
      ],
      total: 1,
    });
    renderRoutePage(RouteModule);
    expect(await screen.findByText('Анна')).toBeVisible();
    expect(screen.getByText(translate('reportsLoginUnknown', 'ru'))).toBeVisible();
    expect(screen.queryByRole('link', { name: /Карточка/ })).toBeNull();
    expect(screen.queryByText('не связан')).toBeNull();
  });

  it('defaults to inactive accounts for an audit-only reader', async () => {
    search.value = {};
    can.mockImplementation((...args: unknown[]) => args[0] === 'audit.read');
    renderRoutePage(RouteModule);
    await screen.findByText('Таких учёток нет');
    expect(api.reportDeadAccounts).toHaveBeenCalledWith({
      days: 90,
      never_logged_in: false,
      limit: 25,
      offset: 0,
    });
    expect(api.listAccess).not.toHaveBeenCalled();
  });

  it('preserves the inactive report threshold, never-logged filter and page offset', async () => {
    search.value = { report: 'inactive', days: 180, never: true, page: 3 };
    renderRoutePage(RouteModule);
    await screen.findByText('Таких учёток нет');
    expect(screen.getByRole('checkbox')).toBeChecked();
    expect(screen.getByRole('combobox', { name: 'Срок' })).toHaveTextContent('180');
    expect(api.reportDeadAccounts).toHaveBeenCalledWith({
      days: 180,
      never_logged_in: true,
      limit: 25,
      offset: 50,
    });
  });
});

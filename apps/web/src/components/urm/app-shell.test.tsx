import * as React from 'react';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { AppShell } from './app-shell';
import { I18nProvider } from '@/i18n/I18nProvider';
import { ThemeProvider } from '@/theme/ThemeProvider';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { Me } from '@/api/types';

const navigate = vi.hoisted(() => vi.fn());
vi.mock('@tanstack/react-router', () => ({
  useRouterState: () => '/',
  useNavigate: () => navigate,
  Link: ({
    to,
    children,
    className,
    onClick,
    'aria-label': ariaLabel,
  }: {
    to: string;
    children: React.ReactNode;
    className?: string;
    onClick?: () => void;
    'aria-label'?: string;
  }) => (
    <a href={to} className={className} onClick={onClick} aria-label={ariaLabel}>
      {children}
    </a>
  ),
}));

const session = vi.hoisted(() => {
  const state: {
    can: ReturnType<typeof vi.fn<(permission: string) => boolean>>;
    role: Me['role'];
  } = {
    can: vi.fn<(permission: string) => boolean>(),
    role: 'urm-admin',
  };
  return state;
});
beforeEach(() => {
  session.can.mockImplementation(() => true);
  session.role = 'urm-admin';
});

vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({
    me: {
      id: 'usr_test',
      login: 'alice',
      display_name: 'Alice Smith',
      role: session.role,
      permissions:
        session.role === null
          ? []
          : [
              'people.read',
              'audit.read',
              'templates.publish',
              'runs.read',
              'sources.manage',
              'secrets.manage',
              'settings.manage',
            ],
    },
    can: session.can,
  }),
}));

vi.mock('@/api', () => ({
  api: {
    logout: vi.fn(),
    getBranding: vi.fn(async () => (await import('@/test/branding')).brandingFixture),
    getVersion: vi.fn().mockResolvedValue({ version: '1.0.0', revision: 'abcdef12' }),
  },
}));

function renderShell(ui: React.ReactElement) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <I18nProvider>
        <ThemeProvider>{ui}</ThemeProvider>
      </I18nProvider>
    </QueryClientProvider>,
  );
}

describe('AppShell', () => {
  it('renders the version and localized documentation in the page footer', async () => {
    localStorage.setItem('urm.language', 'ru');
    const user = userEvent.setup();
    renderShell(
      <AppShell title="Test">
        <div>Body</div>
      </AppShell>,
    );
    const footer = screen.getByRole('contentinfo');
    expect(footer).toHaveAttribute('data-urm-footer');
    expect(await screen.findByText('v1.0.0')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'GitHub' })).toHaveAttribute(
      'href',
      'https://github.com/mlimarenko/URM',
    );
    expect(screen.getByRole('link', { name: 'Документация API' })).toHaveAttribute(
      'href',
      '/swagger.html',
    );
    await user.click(screen.getByRole('button', { name: 'Alice Smith' }));
    await user.click(screen.getByRole('menuitemradio', { name: 'English' }));
    expect(screen.getByRole('link', { name: 'API docs' })).toHaveAttribute('href', '/swagger.html');
  });

  it('keeps language and theme in the account menu and persists both choices', async () => {
    localStorage.setItem('urm.language', 'ru');
    localStorage.setItem('urm.theme', 'light');
    const user = userEvent.setup();
    renderShell(
      <AppShell title="Test">
        <div>Body</div>
      </AppShell>,
    );
    const account = screen.getByRole('button', { name: 'Alice Smith' });
    expect(screen.queryByRole('button', { name: /тему|язык/ })).toBeNull();
    await user.click(account);
    expect(screen.getByRole('menuitemradio', { name: 'Русский' })).toBeChecked();
    await user.click(screen.getByRole('menuitemradio', { name: 'English' }));
    await user.click(account);
    await user.click(screen.getByRole('menuitem', { name: 'Switch to dark theme' }));
    expect(localStorage.getItem('urm.theme')).toBe('dark');
    expect(localStorage.getItem('urm.language')).toBe('en');
    await user.click(account);
    await user.click(screen.getByRole('menuitemradio', { name: 'Русский' }));
    await user.click(account);
    await user.click(screen.getByRole('menuitem', { name: 'Включить светлую тему' }));
  });

  it('includes the visible destination in the back link accessible name', () => {
    localStorage.setItem('urm.language', 'ru');
    renderShell(
      <AppShell title="Person" backTo="/people">
        <div>Body</div>
      </AppShell>,
    );
    const link = screen.getByRole('link', { name: 'К списку — Люди' });
    expect(link).toHaveTextContent('Люди');
    expect(link).toHaveAttribute('href', '/people');
  });

  it('restores the opener after palette Escape, close button and keyboard shortcut', async () => {
    const user = userEvent.setup();
    renderShell(
      <AppShell title="Test">
        <button>Other action</button>
      </AppShell>,
    );
    const trigger = screen.getByRole('button', { name: /^Поиск / });
    expect(trigger.textContent).toContain('Поиск ');
    await user.click(trigger);
    expect(screen.getByRole('dialog')).toBeVisible();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(trigger).toHaveFocus();
    });
    await user.click(trigger);
    await user.click(screen.getByRole('button', { name: 'Закрыть' }));
    await waitFor(() => {
      expect(trigger).toHaveFocus();
    });
    const other = screen.getByRole('button', { name: 'Other action' });
    other.focus();
    await user.keyboard('{Control>}k{/Control}');
    expect(screen.getByRole('dialog')).toBeVisible();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(other).toHaveFocus();
    });
  });

  it('uses the current section search on Enter before the directory debounce', async () => {
    const user = userEvent.setup();
    renderShell(
      <AppShell title="Test">
        <div>Body</div>
      </AppShell>,
    );
    await user.click(screen.getByRole('button', { name: /^Поиск / }));
    await user.keyboard('Отчёты{Enter}');
    expect(navigate).toHaveBeenCalledWith({ to: '/reports' });
  });

  it('does not restore palette focus over the destination after selection', async () => {
    const user = userEvent.setup();
    renderShell(
      <AppShell title="Test">
        <button>Destination</button>
      </AppShell>,
    );
    const destination = screen.getByRole('button', { name: 'Destination' });
    navigate.mockImplementationOnce(() => {
      destination.focus();
    });
    await user.click(screen.getByRole('button', { name: /^Поиск / }));
    await user.click(screen.getByRole('button', { name: /Люди/ }));
    expect(navigate).toHaveBeenCalledWith({ to: '/people' });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    });
    expect(screen.getByRole('button', { name: /^Поиск / })).not.toHaveFocus();
  });
  it('keeps logout available for an authenticated principal without a role', async () => {
    session.role = null;
    session.can.mockReturnValue(false);
    renderShell(
      <AppShell title="No role">
        <div>Body</div>
      </AppShell>,
    );
    expect(screen.queryByRole('link', { name: 'Люди' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Alice Smith' }));
    expect(screen.getByText('Без роли')).toBeVisible();
    expect(screen.getByRole('menuitem', { name: 'Выйти' })).toBeEnabled();
  });

  it('hides sections whose permissions are denied', async () => {
    session.can.mockImplementation(
      (permission) => permission !== 'secrets.manage' && permission !== 'settings.manage',
    );
    renderShell(
      <AppShell title="Restricted">
        <div>Body</div>
      </AppShell>,
    );
    const checkLinks = () => {
      expect(screen.queryByRole('link', { name: 'Секреты' })).not.toBeInTheDocument();
      expect(screen.queryByRole('link', { name: 'Настройки' })).not.toBeInTheDocument();
      expect(screen.getByRole('link', { name: 'Обзор' })).toBeVisible();
    };
    checkLinks();
    await userEvent.click(screen.getByRole('button', { name: 'Открыть навигацию' }));
    checkLinks();
  });

  it('closes the account menu with Escape and restores focus to its trigger', async () => {
    renderShell(
      <AppShell title="Account">
        <div>Body</div>
      </AppShell>,
    );
    const trigger = screen.getByRole('button', { name: 'Alice Smith' });
    await userEvent.click(trigger);
    expect(screen.getByText('Выйти')).toBeVisible();
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByText('Выйти')).not.toBeInTheDocument();
      expect(trigger).toHaveFocus();
    });
  });

  it('renders the approved sections in task-oriented groups with a skip link', () => {
    renderShell(
      <AppShell title="Test Dashboard">
        <div>Content body</div>
      </AppShell>,
    );

    const skipLink = screen.getByText('Перейти к содержимому');
    expect(skipLink).toBeInTheDocument();
    expect(skipLink).toHaveAttribute('href', '#main-content');

    expect(screen.getByText('Test Dashboard')).toBeInTheDocument();
    expect(screen.getByText('Content body')).toBeInTheDocument();

    expect(screen.getAllByText('Обзор').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Люди').length).toBeGreaterThan(0);
    expect(screen.queryByRole('link', { name: 'Доступы' })).toBeNull();
    expect(screen.getAllByText('Уведомления').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Процессы').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Запуски').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Отчёты').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Журнал').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Источники').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Секреты').length).toBeGreaterThan(0);
    expect(screen.getAllByText('Настройки').length).toBeGreaterThan(0);
    for (const label of ['Работа', 'Автоматизация', 'Контроль', 'Администрирование']) {
      expect(screen.getByText(label)).toBeVisible();
    }
  });

  it('lets an access-only reader find reports without exposing the audit log', () => {
    session.can.mockImplementation((permission) => permission === 'access.read');
    renderShell(
      <AppShell title="Reports">
        <div>Body</div>
      </AppShell>,
    );
    expect(screen.getByRole('link', { name: 'Отчёты' })).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Журнал' })).toBeNull();
    expect(screen.queryByRole('link', { name: 'Доступы' })).toBeNull();
  });

  it('does not leave empty group headings when RBAC hides their sections', () => {
    session.can.mockImplementation((permission) => permission === 'runs.read');
    renderShell(
      <AppShell title="Runs">
        <div>Body</div>
      </AppShell>,
    );
    expect(screen.getByText('Автоматизация')).toBeVisible();
    for (const label of ['Работа', 'Контроль', 'Администрирование']) {
      expect(screen.queryByText(label)).not.toBeInTheDocument();
    }
    expect(screen.queryByRole('link', { name: 'Настройки' })).not.toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Запуски' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Обзор' })).toBeVisible();
  });

  it('toggles mobile Radix Sheet navigation on mobile trigger click and handles escape', async () => {
    renderShell(
      <AppShell title="Mobile View">
        <div>Body</div>
      </AppShell>,
    );

    const menuButton = screen.getByRole('button', { name: 'Открыть навигацию' });
    await userEvent.click(menuButton);

    const dialog = await screen.findByRole('dialog');
    expect(dialog).toBeInTheDocument();

    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
      expect(menuButton).toHaveFocus();
    });
  });
});

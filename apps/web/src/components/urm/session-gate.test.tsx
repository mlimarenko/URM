import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { api, ApiError } from '@/api';
import { I18nProvider } from '@/i18n/I18nProvider';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { brandingFixture } from '@/test/branding';
import { SessionProvider } from '@/hooks/session-provider';

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).createApiMock(importOriginal, {
    getMe: vi.fn(),
    getAuthMethods: vi.fn(),
    loginLocal: vi.fn(),
  }),
);
vi.mock('@tanstack/react-router', () => ({
  useRouterState: ({ select }: { select: (state: unknown) => unknown }) =>
    select({
      matches: [
        { meta: [{ title: 'URM Console' }] },
        {
          meta: [
            {
              title:
                localStorage.getItem('urm.language') === 'en'
                  ? 'Detail — URM Console'
                  : 'Карточка — URM Console',
            },
          ],
        },
      ],
    }),
}));

import { SessionGate } from './session-gate';

function renderGate() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData(['branding'], brandingFixture);
  const view = render(
    <QueryClientProvider client={client}>
      <I18nProvider>
        <SessionProvider>
          <SessionGate>
            <p>ready</p>
          </SessionGate>
        </SessionProvider>
      </I18nProvider>
    </QueryClientProvider>,
  );
  return { ...view, client };
}

describe('session gate', () => {
  beforeEach(() => {
    localStorage.clear();
    vi.resetAllMocks();
    vi.mocked(api.getMe).mockRejectedValue(new ApiError(401, 'unauthorized'));
    vi.mocked(api.getAuthMethods).mockResolvedValue({ oidc: true, local: false });
  });

  it('announces a pending session through the native status output', () => {
    vi.mocked(api.getMe).mockReturnValue(
      new Promise(() => {
        /* Hold the session request pending. */
      }),
    );
    renderGate();
    const status = screen.getByRole('status');
    expect(status.tagName).toBe('OUTPUT');
    expect(api.getAuthMethods).not.toHaveBeenCalled();
  });

  it('gives the sign-in screen its own localized title instead of the protected route title', async () => {
    document.title = 'Обзор рисков — URM Console';
    renderGate();
    await screen.findByRole('link', { name: 'Войти через SSO' });
    expect(document.title).toBe('Вход — URM Console');
    await userEvent.click(screen.getByRole('button', { name: 'Переключить язык на английский' }));
    expect(document.title).toBe('Sign in — URM Console');
  });

  it('returns the current deep route title after local login and restores sign-in on logout', async () => {
    vi.mocked(api.getAuthMethods).mockResolvedValue({ oidc: false, local: true });
    const { client } = renderGate();
    await userEvent.click(
      await screen.findByRole('button', { name: 'Переключить язык на английский' }),
    );
    expect(document.title).toBe('Sign in — URM Console');
    await userEvent.type(screen.getByLabelText('Username'), 'test-admin');
    await userEvent.type(screen.getByLabelText('Password'), 'synthetic-input');
    vi.mocked(api.loginLocal).mockResolvedValue(undefined);
    vi.mocked(api.getMe).mockResolvedValue({
      subject: 'local:test',
      display_name: 'Test',
      role: 'urm-admin',
      permissions: [],
    });
    await userEvent.click(screen.getByRole('button', { name: 'Sign in' }));
    await screen.findByText('ready');
    expect(document.title).toBe('Detail — URM Console');
    vi.mocked(api.getMe).mockRejectedValue(new ApiError(401, 'unauthorized'));
    await client.invalidateQueries({ queryKey: ['auth', 'me'] });
    await screen.findByRole('button', { name: 'Sign in' });
    expect(document.title).toBe('Sign in — URM Console');
  });

  it.each([
    { oidc: true, local: false },
    { oidc: false, local: true },
    { oidc: true, local: true },
    { oidc: false, local: false },
  ])('offers exactly the configured methods: %j', async (methods) => {
    vi.mocked(api.getAuthMethods).mockResolvedValue(methods);
    renderGate();
    await waitFor(() => {
      expect(screen.queryByRole('status')).not.toBeInTheDocument();
    });
    expect(Boolean(screen.queryByRole('link', { name: 'Войти через SSO' }))).toBe(methods.oidc);
    expect(Boolean(screen.queryByLabelText('Имя пользователя'))).toBe(methods.local);
    if (methods.oidc) {
      expect(screen.getByRole('link', { name: 'Войти через SSO' })).toHaveAttribute(
        'href',
        '/api/auth/login',
      );
    }
    if (methods.local) {
      expect(screen.getByLabelText('Имя пользователя')).toBeRequired();
      expect(screen.getByLabelText('Имя пользователя')).toHaveAttribute('autocomplete', 'username');
      expect(screen.getByLabelText('Пароль')).toBeRequired();
      expect(screen.getByLabelText('Пароль')).toHaveAttribute('autocomplete', 'current-password');
      expect(screen.getByLabelText('Пароль')).toHaveAttribute('type', 'password');
    }
  });

  it('does not fetch methods for an authenticated session', async () => {
    vi.mocked(api.getMe).mockResolvedValue({
      subject: 'local:test',
      display_name: 'Test',
      role: 'urm-admin',
      permissions: [],
    });
    renderGate();
    await screen.findByText('ready');
    expect(api.getAuthMethods).not.toHaveBeenCalled();
  });

  it('does not guess login methods while availability is loading', async () => {
    vi.mocked(api.getAuthMethods).mockReturnValue(
      new Promise(() => {
        /* Hold method discovery pending. */
      }),
    );
    renderGate();
    await screen.findByRole('heading', { name: 'URM — управление доступами' });
    expect(screen.getByRole('status')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Войти через SSO' })).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Пароль')).not.toBeInTheDocument();
  });

  it('shows an offline availability error without fallback and retries the query', async () => {
    vi.mocked(api.getAuthMethods)
      .mockRejectedValueOnce(new TypeError('private network detail'))
      .mockResolvedValueOnce({ oidc: false, local: true });
    renderGate();
    expect(await screen.findByRole('alert')).toHaveTextContent('Не удалось загрузить данные');
    expect(screen.queryByText('private network detail')).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Войти через SSO' })).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Пароль')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Повторить' }));
    await screen.findByLabelText('Пароль');
    expect(api.getAuthMethods).toHaveBeenCalledTimes(2);
  });

  async function fillLocalForm() {
    vi.mocked(api.getAuthMethods).mockResolvedValue({ oidc: false, local: true });
    renderGate();
    await userEvent.type(await screen.findByLabelText('Имя пользователя'), 'test-admin');
    await userEvent.type(screen.getByLabelText('Пароль'), 'synthetic-invalid-input');
  }

  it('requires both credentials before submitting', async () => {
    vi.mocked(api.getAuthMethods).mockResolvedValue({ oidc: false, local: true });
    renderGate();
    await userEvent.click(await screen.findByRole('button', { name: 'Войти' }));
    expect(api.loginLocal).not.toHaveBeenCalled();
    await userEvent.type(screen.getByLabelText('Имя пользователя'), 'test-admin');
    await userEvent.click(screen.getByRole('button', { name: 'Войти' }));
    expect(api.loginLocal).not.toHaveBeenCalled();
  });

  it('disables the form and prevents double submission while login is pending', async () => {
    let reject!: (failure: unknown) => void;
    vi.mocked(api.loginLocal).mockReturnValue(
      new Promise((_, fail) => {
        reject = fail;
      }),
    );
    await fillLocalForm();
    await userEvent.dblClick(screen.getByRole('button', { name: 'Войти' }));
    expect(api.loginLocal).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('button', { name: 'Входим…' })).toBeDisabled();
    expect(screen.getByLabelText('Имя пользователя')).toBeDisabled();
    expect(screen.getByLabelText('Пароль')).toBeDisabled();
    reject(new ApiError(401, 'private credential detail'));
    await screen.findByRole('alert');
    expect(screen.getByLabelText('Пароль')).toHaveValue('');
    expect(screen.getByRole('button', { name: 'Войти' })).toBeEnabled();
  });

  it.each([
    [401, 'Неверное имя пользователя или пароль.', 'Invalid username or password.'],
    [
      429,
      'Слишком много попыток входа. Попробуйте позже.',
      'Too many sign-in attempts. Try again later.',
    ],
    [403, 'Не удалось войти. Попробуйте ещё раз.', 'Could not sign in. Try again.'],
    [503, 'Не удалось войти. Попробуйте ещё раз.', 'Could not sign in. Try again.'],
    [500, 'Не удалось войти. Попробуйте ещё раз.', 'Could not sign in. Try again.'],
  ])(
    'translates HTTP %s without leaking details and clears the attempted password',
    async (status, ru, en) => {
      vi.mocked(api.loginLocal).mockRejectedValue(
        new ApiError(status, 'private credential detail'),
      );
      await fillLocalForm();
      await userEvent.click(screen.getByRole('button', { name: 'Войти' }));
      expect(await screen.findByRole('alert')).toHaveTextContent(ru);
      expect(screen.queryByText('private credential detail')).not.toBeInTheDocument();
      expect(screen.getByLabelText('Пароль')).toHaveValue('');
      expect(screen.getByLabelText('Имя пользователя')).toHaveValue('test-admin');
      if (status === 401) {
        expect(screen.getByLabelText('Пароль')).toHaveAttribute('aria-invalid', 'true');
        expect(screen.getByLabelText('Имя пользователя')).toHaveAttribute('aria-invalid', 'true');
        expect(screen.getByLabelText('Пароль')).toHaveAccessibleDescription(ru);
      }
      await userEvent.click(screen.getByRole('button', { name: 'Переключить язык на английский' }));
      expect(screen.getByRole('alert')).toHaveTextContent(en);
      expect(screen.getByLabelText('Password')).toHaveValue('');
    },
  );

  it('handles a network failure without retaining the password or exposing raw details', async () => {
    vi.mocked(api.loginLocal).mockRejectedValue(new TypeError('private transport detail'));
    await fillLocalForm();
    await userEvent.click(screen.getByRole('button', { name: 'Войти' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Не удалось войти. Попробуйте ещё раз.',
    );
    expect(screen.queryByText('private transport detail')).not.toBeInTheDocument();
    expect(screen.getByLabelText('Пароль')).toHaveValue('');
    expect(screen.getByRole('button', { name: 'Войти' })).toBeEnabled();
  });

  it('allows retry after invalid credentials and refetches the real session query on success', async () => {
    vi.mocked(api.loginLocal)
      .mockRejectedValueOnce(new ApiError(401, 'invalid'))
      .mockResolvedValueOnce(undefined);
    await fillLocalForm();
    await userEvent.click(screen.getByRole('button', { name: 'Войти' }));
    await screen.findByRole('alert');
    expect(api.getMe).toHaveBeenCalledTimes(1);
    expect(screen.getByLabelText('Пароль')).toHaveValue('');
    await userEvent.type(screen.getByLabelText('Пароль'), 'synthetic-retry-input');
    vi.mocked(api.getMe).mockResolvedValueOnce({
      subject: 'local:test-admin',
      display_name: 'Test admin',
      role: 'urm-admin',
      permissions: [],
    });
    await userEvent.click(screen.getByRole('button', { name: 'Войти' }));
    await screen.findByText('ready');
    expect(api.loginLocal).toHaveBeenCalledTimes(2);
    expect(api.getMe).toHaveBeenCalledTimes(2);
    expect(screen.queryByLabelText('Пароль')).not.toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('uses the 24/32 rem heading token and wrapping classes on the sign-in heading', async () => {
    renderGate();
    const heading = await screen.findByRole('heading', {
      level: 1,
      name: 'URM — управление доступами',
    });
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1);
    expect(heading.className).toContain('text-2xl');
    expect(heading.className).toContain('min-w-0');
    expect(heading.className).toContain('text-foreground');
    expect(heading.className).toContain('[overflow-wrap:anywhere]');
    expect(heading.className).not.toContain('text-lg');
    expect(heading.className).not.toContain('text-[24px]');

    await userEvent.click(screen.getByRole('button', { name: 'Переключить язык на английский' }));
    expect(screen.getByRole('heading', { level: 1, name: 'URM — access management' })).toBe(
      heading,
    );
  });
});

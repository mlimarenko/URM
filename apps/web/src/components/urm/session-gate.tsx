import { useEffect, useId, useState, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useRouterState } from '@tanstack/react-router';
import { api, ApiError } from '@/api';
import { useLanguage } from '@/i18n/context';
import { useSession } from '@/hooks/use-session';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { ErrorState } from './states';
import { LanguageToggle } from '@/i18n/LanguageToggle';
import { translate, useText, type MessageKey } from '@/i18n/messages';
import { Brand } from './branding';

type LoginFailure = 'invalid' | 'limited' | 'failed';
const LOGIN_FAILURE_LABELS: Record<LoginFailure, MessageKey> = {
  invalid: 'localLoginInvalid',
  limited: 'localLoginLimited',
  failed: 'localLoginFailed',
};

function loginFailure(error_: unknown): LoginFailure {
  if (error_ instanceof ApiError && error_.status === 401) return 'invalid';
  if (error_ instanceof ApiError && error_.status === 429) return 'limited';
  return 'failed';
}

function LocalLoginForm() {
  const t = useText();
  const client = useQueryClient();
  const id = useId();
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<LoginFailure | null>(null);
  async function signIn() {
    if (pending) return;
    setPending(true);
    setError(null);
    try {
      await api.loginLocal({ username: username.trim().toLowerCase(), password: password.trim() });
      setPassword('');
      await client.cancelQueries({ queryKey: ['auth', 'me'] });
      await client.invalidateQueries({ queryKey: ['auth', 'me'] });
    } catch (error_) {
      setError(loginFailure(error_));
    } finally {
      setPassword('');
      setPending(false);
    }
  }
  return (
    <form
      className="flex flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        void signIn();
      }}
    >
      <div className="flex flex-col gap-2">
        <label className="text-sm font-medium" htmlFor={`${id}-username`}>
          {t('localLoginUsername')}
        </label>
        <Input
          id={`${id}-username`}
          value={username}
          onChange={(event) => {
            setUsername(event.target.value);
          }}
          autoComplete="username"
          autoCapitalize="none"
          spellCheck={false}
          maxLength={64}
          required
          disabled={pending}
          aria-invalid={error === 'invalid'}
          aria-describedby={error ? `${id}-error` : undefined}
        />
      </div>
      <div className="flex flex-col gap-2">
        <label className="text-sm font-medium" htmlFor={`${id}-password`}>
          {t('localLoginPassword')}
        </label>
        <Input
          id={`${id}-password`}
          type="password"
          value={password}
          onChange={(event) => {
            setPassword(event.target.value);
          }}
          autoComplete="current-password"
          maxLength={256}
          required
          disabled={pending}
          aria-invalid={error === 'invalid'}
          aria-describedby={error ? `${id}-error` : undefined}
        />
      </div>
      {error ? (
        <p id={`${id}-error`} role="alert" className="text-sm text-destructive">
          {t(LOGIN_FAILURE_LABELS[error])}
        </p>
      ) : null}
      <Button type="submit" disabled={pending}>
        {t(pending ? 'localLoginPending' : 'localLoginAction')}
      </Button>
    </form>
  );
}

function SignedOut() {
  const t = useText();
  const { language } = useLanguage();
  const methods = useQuery({
    queryKey: ['auth', 'methods'],
    queryFn: api.getAuthMethods,
    retry: false,
  });
  // Заголовок маршрута описывает защищённую страницу; экрану входа нужен свой.
  // Подписка на meta матчей переустанавливает его после каждого пересчёта head.
  const routeTitles = useRouterState({
    select: (s) =>
      s.matches
        .flatMap((match) => match.meta ?? [])
        .map((meta) => meta?.title)
        .findLast((title) => title !== undefined),
  });
  useEffect(() => {
    document.title = translate('metaSignInTitle', language);
    return () => {
      if (routeTitles !== undefined) document.title = routeTitles;
    };
  }, [language, routeTitles]);
  const denied = new URLSearchParams(window.location.search).get('auth') === 'denied';
  return (
    <main className="flex min-h-dvh items-center justify-center px-4 py-8">
      <section className="flex w-full max-w-sm flex-col gap-4 rounded-lg border bg-card p-6">
        <Brand />
        <div className="flex items-start justify-between gap-2">
          <h1 className="min-w-0 text-2xl font-semibold tracking-tight text-foreground [overflow-wrap:anywhere]">
            {t('signinTitle')}
          </h1>
          <LanguageToggle />
        </div>
        {denied ? (
          <p className="text-sm text-muted-foreground" role="alert">
            {t('signinDenied')}
          </p>
        ) : null}
        {methods.isPending ? (
          <output className="text-sm text-muted-foreground">{t('sessionChecking')}</output>
        ) : null}
        {methods.isError ? (
          <ErrorState
            error={methods.error}
            onRetry={() => {
              void methods.refetch();
            }}
          />
        ) : null}
        {methods.data?.local ? <LocalLoginForm /> : null}
        {methods.data?.oidc ? (
          <Button asChild variant={methods.data.local ? 'outline' : 'default'}>
            <a href={api.loginUrl()}>{t('signinAction')}</a>
          </Button>
        ) : null}
      </section>
    </main>
  );
}

export function SessionGate({ children }: Readonly<{ children: ReactNode }>) {
  const { query, me } = useSession();
  const t = useText();
  if (query.isPending)
    return <output className="block p-8 text-muted-foreground">{t('sessionChecking')}</output>;
  if (query.error instanceof ApiError && query.error.status === 401) return <SignedOut />;
  if (query.error)
    return (
      <ErrorState
        error={query.error}
        onRetry={() => {
          void query.refetch();
        }}
      />
    );
  if (!me) return null;
  return children;
}

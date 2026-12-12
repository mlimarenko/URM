import type { ReactNode } from 'react';
import { render, type RenderResult } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { I18nProvider } from '@/i18n/I18nProvider';
import { SessionContext, type SessionValue } from '@/hooks/use-session';

/** Сессия для тестов, которым нужен контекст useSession. */
const testSession: SessionValue = {
  me: null,
  query: {} as SessionValue['query'],
  can: () => true,
};

/**
 * Render a page or dialog inside the providers every route test needs: a React
 * Query client that never retries, the i18n provider and, by default, a test
 * session. Pass `withSession: false` for pages that mock `useSession` itself.
 */
export function renderWithProviders(
  ui: ReactNode,
  options: { withSession?: boolean } = {},
): RenderResult {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const body =
    options.withSession === false ? (
      ui
    ) : (
      <SessionContext.Provider value={testSession}>{ui}</SessionContext.Provider>
    );
  return render(
    <QueryClientProvider client={queryClient}>
      <I18nProvider>{body}</I18nProvider>
    </QueryClientProvider>,
  );
}

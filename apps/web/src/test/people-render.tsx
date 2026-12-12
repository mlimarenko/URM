import type { ReactNode } from 'react';
import { render, type RenderResult } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { I18nProvider } from '@/i18n/I18nProvider';
import { SessionProvider } from '@/hooks/session-provider';

/**
 * Общая обвязка диалогов и панелей «Людей»: Query-клиент без повторов, i18n и
 * SessionProvider. `withSession` выключают там, где сессию подменяют целиком.
 */
export function renderPeople(ui: ReactNode, options: { withSession?: boolean } = {}): RenderResult {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const body = options.withSession === false ? ui : <SessionProvider>{ui}</SessionProvider>;
  return render(
    <QueryClientProvider client={queryClient}>
      <I18nProvider>{body}</I18nProvider>
    </QueryClientProvider>,
  );
}

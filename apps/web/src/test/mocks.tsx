import type { AriaAttributes, ReactNode } from 'react';
import { vi } from 'vitest';

/**
 * The `@/api` vi.mock body: keeps the real module's exports and replaces only
 * the named `api` methods, so provider and type imports stay real. Call it from
 * the mock factory, `vi.mock('@/api', (importOriginal) => createApiMock(...))`.
 */
export async function createApiMock(
  importOriginal: () => Promise<Record<string, unknown>>,
  overrides: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const actual = await importOriginal();
  return {
    ...actual,
    api: {
      ...(actual.api as Record<string, unknown>),
      ...overrides,
    },
  };
}

export interface RouterMockOptions {
  /** Pathname the mocked `useRouterState` selector receives. */
  pathname: string;
  /** Params exposed by `useParams`; omitted for routes without a `$param`. */
  params?: Record<string, string>;
  /** Разобранный поиск, который вернёт `Route.useSearch()`. */
  search?: Record<string, unknown>;
}

/** Наборы подменяемых методов API по сценарию теста. */
const API_OVERRIDES: Record<string, Record<string, unknown>> = {
  sources: {
    listProviders: vi.fn(),
    listSecrets: vi.fn(),
    createSource: vi.fn(),
    updateSource: vi.fn(),
  },
  secrets: { listSecrets: vi.fn(), createSecret: vi.fn(), deleteSecret: vi.fn() },
  canvas: { listActions: vi.fn(), listSecrets: vi.fn() },
  'people-requests': {
    getMe: vi.fn(),
    listPersonRequests: vi.fn(),
    approvePersonRequest: vi.fn(),
    rejectPersonRequest: vi.fn(),
  },
  'people-create': {
    getMe: vi.fn(),
    listSources: vi.fn(),
    createPerson: vi.fn(),
    getPersonRequest: vi.fn(),
  },
};

/**
 * Готовая фабрика для `vi.mock('@/api', …)`: тест называет сценарий, обвязку с
 * динамическим импортом и набор подмен держит этот модуль.
 */
export function apiMockFor(kind: keyof typeof API_OVERRIDES) {
  return async (importOriginal: () => Promise<Record<string, unknown>>) =>
    createApiMock(importOriginal, API_OVERRIDES[kind] ?? {});
}

/** Factory for the `@tanstack/react-router` vi.mock shared by route tests. */
export function createRouterMock({ pathname, params, search }: RouterMockOptions) {
  return {
    createFileRoute: () => (routeOptions: unknown) => ({
      options: routeOptions,
      ...(params === undefined ? {} : { useParams: () => params }),
      // Every route exposes useSearch; tests that care pass an explicit value.
      useSearch: () => search ?? {},
    }),
    // Двойник ссылки: настоящий адрес маршрута (иначе правила доступности
    // требуют не ссылку вовсе), а `search` — в data-атрибуте для проверки
    // намерения навигации.
    Link: ({
      children,
      to,
      search,
      'aria-label': label,
      'aria-current': current,
    }: AriaAttributes & { children?: ReactNode; to?: string; search?: unknown }) => (
      <a
        href={typeof to === 'string' && to ? to : '/people'}
        data-search={JSON.stringify(search ?? null)}
        aria-label={label}
        aria-current={current}
      >
        {children}
      </a>
    ),
    Outlet: () => null,
    useNavigate: () => vi.fn(),
    useRouterState: ({
      select,
    }: {
      select: (state: { location: { pathname: string } }) => unknown;
    }) => select({ location: { pathname } }),
    useBlocker: () => ({ status: 'idle' }),
  };
}

/** `AppShell` vi.mock that renders its `actions` and `children` inline. */
export const appShellMock = {
  AppShell: ({ children, actions }: { children?: ReactNode; actions?: ReactNode }) => (
    <div>
      {actions}
      {children}
    </div>
  ),
};

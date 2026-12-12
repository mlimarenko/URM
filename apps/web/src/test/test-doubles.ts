import { createContext } from 'react';
import { vi } from 'vitest';
import type { SessionValue } from '@/hooks/use-session';
import { createApiMock } from './mocks';

/**
 * Shared module doubles for route tests. `vi.mock` is hoisted above imports,
 * so its factory cannot close over ordinary bindings; each test keeps its own
 * `vi.mock` call and imports the double through `await import('@/test/test-doubles')`
 * inside the factory, while the test itself imports the same object for asserts.
 */

/** Toast spies returned for the mocked `sonner` module. */
export const toasts = { error: vi.fn(), success: vi.fn() };

/** Module shape handed to `vi.mock('sonner', ...)`. */
export const sonner = { toast: toasts };

/** Module shape handed to `vi.mock('@/hooks/use-session', ...)`. */
export const session = {
  useSession: () => ({ can: () => true, me: { permissions: ['secrets.manage'] }, query: {} }),
};

/** Session double that grants exactly `permissions`, for permission-gated tests. */
export function sessionFor(permissions: readonly string[]) {
  return {
    useSession: () => ({ can: (permission: string) => permissions.includes(permission) }),
  };
}

/**
 * Общий API-двойник панелей запуска: журнал шага и результаты инструментов
 * читают одни и те же ручки, поэтому один объект питает оба теста.
 */
export const runToolApiMocks = {
  getRunStepLogs: vi.fn(),
  getRunToolResults: vi.fn(),
  cleanupRunToolResults: vi.fn(),
  cleanupRunData: vi.fn(),
  downloadRunToolOutput: vi.fn(),
  downloadRunToolArtifact: vi.fn(),
  permissions: ['runs.read', 'runs.tools.cleanup'],
};

/** Фабрики `vi.mock('@/api', ...)` для панели журнала и панели результатов. */
export function runStepApiMock(importOriginal: () => Promise<Record<string, unknown>>) {
  return createApiMock(importOriginal, runToolApiMocks);
}
export function runToolApiMock(importOriginal: () => Promise<Record<string, unknown>>) {
  return createApiMock(importOriginal, runToolApiMocks);
}

/** Модуль сессии с правами панелей запуска (читает права на момент вызова). */
export const runToolSession = {
  useSession: () => ({
    can: (permission: string) => runToolApiMocks.permissions.includes(permission),
  }),
};

/**
 * Полный модуль сессии для мока: контекст нужен общему `renderWithProviders`,
 * который импортирует его из замоканного модуля.
 */
export const sessionModule = {
  SessionContext: createContext<SessionValue | null>(null),
  ...session,
};

// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AnyRouter } from '@tanstack/react-router';

import { loadTelemetryConfig, readConsent, resetConsentStore } from './consent';
import { flush, resetClient, setCurrentRoute, track } from './client';
import { installTelemetry, resetTelemetry } from './install';
import { errorFingerprint, sanitizeRoute, sanitizeToken } from './taxonomy';

const CONFIG_ENDPOINT = '/api/telemetry/config';
const RUM_ENDPOINT = '/api/telemetry/rum';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('taxonomy', () => {
  it('sanitizes routes and tokens and creates stable 8-hex fingerprints', () => {
    expect(sanitizeRoute('/people/$id')).toBe('/people/$id');
    expect(sanitizeRoute('/people/123?tab=access')).toBeUndefined();
    expect(sanitizeToken('TypeError: secret', 32)).toBe('TypeErrorsecret');
    expect(errorFingerprint('TypeError', 'index.js', 1, 2)).toMatch(/^[0-9a-f]{8}$/);
  });
});

describe('operator telemetry config and client', () => {
  let fetchMock: ReturnType<typeof vi.fn<typeof fetch>>;

  beforeEach(() => {
    resetTelemetry();
    resetConsentStore();
    resetClient();
    fetchMock = vi.fn<typeof fetch>(() => Promise.resolve(jsonResponse({ enabled: true })));
    vi.stubGlobal('fetch', fetchMock);
  });

  afterEach(() => {
    resetTelemetry();
    vi.unstubAllGlobals();
  });

  it('loads enabled=true from /api/telemetry/config without credentials or referrer', async () => {
    await loadTelemetryConfig();
    expect(readConsent()).toBe('granted');
    expect(fetchMock).toHaveBeenCalledWith(CONFIG_ENDPOINT, {
      method: 'GET',
      credentials: 'omit',
      cache: 'no-store',
      referrerPolicy: 'no-referrer',
    });
  });

  it.each([
    ['disabled config', () => Promise.resolve(jsonResponse({ enabled: false }))],
    ['invalid JSON', () => Promise.resolve(jsonResponse({}))],
    ['HTTP 503', () => Promise.resolve(new Response('', { status: 503 }))],
    ['network error', () => Promise.reject(new Error('offline'))],
  ])('keeps collection off on %s', async (_label, response) => {
    fetchMock.mockImplementationOnce(response);
    await loadTelemetryConfig();
    expect(readConsent()).toBe('denied');
    setCurrentRoute('/runs');
    track({ name: 'process_run_started' });
    await flush();
    expect(fetchMock.mock.calls.filter(([url]) => url === RUM_ENDPOINT)).toHaveLength(0);
  });

  it('installs once, starts when config enables telemetry, and posts to /api/telemetry/rum', async () => {
    const router = {
      state: { matches: [{ routeId: '/runs' }] },
      subscribe: vi.fn(() => () => undefined),
    };
    fetchMock.mockImplementation((input) => {
      if (input === CONFIG_ENDPOINT) return Promise.resolve(jsonResponse({ enabled: true }));
      return Promise.resolve(new Response(null, { status: 202 }));
    });
    installTelemetry(router as unknown as AnyRouter);
    await loadTelemetryConfig();
    await flush();
    const rumCalls = fetchMock.mock.calls.filter(([url]) => url === RUM_ENDPOINT);
    expect(rumCalls).toHaveLength(1);
    expect(rumCalls[0]?.[0]).toBe(RUM_ENDPOINT);
  });
});

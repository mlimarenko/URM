import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AnyRouter } from '@tanstack/react-router';
import { reportApiFailure } from './api-failure';
import { flush, installClient, resetClient, setCurrentRoute, track } from './client';
import {
  applyConsentIdentity,
  CONSENT_STORAGE_KEY,
  installConsentStorageSync,
  readConsent,
  writeConsent,
} from './consent';
import { startErrors } from './errors';
import { installTelemetry, resetTelemetry } from './install';
import { errorFingerprint, normalizeApiRoute, routeFromMatches } from './taxonomy';
import { ratingFor } from './vitals';

const RUM_ENDPOINT = '/api/telemetry/rum';
const PREFERENCE_ENDPOINT = '/api/me/preferences/telemetry-consent';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function requestUrl(input: RequestInfo | URL): string {
  if (typeof input === 'string') return input;
  return input instanceof URL ? input.href : input.url;
}

/** Minimal JSON endpoint double: preference calls by method, RUM as accepted. */
function preferenceFetch(handler: (method: string) => Response | Promise<Response>) {
  return vi.fn((input: RequestInfo | URL, init?: RequestInit) =>
    Promise.resolve(
      requestUrl(input) === PREFERENCE_ENDPOINT
        ? handler(init?.method ?? 'GET')
        : new Response(null, { status: 202 }),
    ),
  );
}

function rumCalls(mock: ReturnType<typeof preferenceFetch>) {
  return mock.mock.calls.filter((call) => requestUrl(call[0]) === RUM_ENDPOINT);
}

function fetchMock() {
  return vi.fn().mockResolvedValue(new Response(null, { status: 202 }));
}

function sentBody(mock: ReturnType<typeof fetchMock>, index = 0): Record<string, unknown> {
  const call = mock.mock.calls[index] as unknown as [string, RequestInit];
  const body = call[1].body;
  if (typeof body !== 'string') throw new Error('expected a JSON string body');
  return JSON.parse(body) as Record<string, unknown>;
}

function sentEvents(mock: ReturnType<typeof fetchMock>, index = 0): Record<string, unknown>[] {
  return sentBody(mock, index).events as Record<string, unknown>[];
}

function fakeRouter(initial: string) {
  let matches = [{ routeId: initial }];
  let handler: (() => void) | undefined;
  return {
    get state() {
      return { matches };
    },
    subscribe: (_event: string, callback: () => void) => {
      handler = callback;
      return () => {
        handler = undefined;
      };
    },
    resolve(routeId: string) {
      matches = [{ routeId }];
      handler?.();
    },
  };
}

beforeEach(() => {
  resetTelemetry();
  window.localStorage.clear();
});

afterEach(() => {
  resetTelemetry();
  resetClient();
  vi.unstubAllGlobals();
});

describe('event taxonomy', () => {
  it('keeps only the API resource prefix', () => {
    expect(normalizeApiRoute('/api/people/123/grants?tab=access')).toBe('/api/people/*');
    expect(normalizeApiRoute('/api/runs')).toBe('/api/runs');
    expect(normalizeApiRoute('/api/runs/abc/events')).toBe('/api/runs/*');
    expect(normalizeApiRoute('/version')).toBe('/api');
  });

  it('produces a stable eight-hex error fingerprint', () => {
    const first = errorFingerprint('TypeError', 'index-abc.js', 12, 34);
    expect(first).toMatch(/^[0-9a-f]{8}$/);
    expect(errorFingerprint('TypeError', 'index-abc.js', 12, 34)).toBe(first);
    expect(errorFingerprint('TypeError', 'index-abc.js', 12, 35)).not.toBe(first);
  });

  it('resolves the last route template', () => {
    expect(routeFromMatches([{ routeId: '__root__' }, { routeId: '/people/$id' }])).toBe(
      '/people/$id',
    );
    expect(routeFromMatches([{ routeId: '/processes/catalog/forms' }])).toBe(
      '/processes/catalog/forms',
    );
    expect(routeFromMatches([{ routeId: '__root__' }])).toBeUndefined();
  });
});

describe('consent gate', () => {
  it('omits credentials on the unload request too', () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    vi.stubGlobal('navigator', { sendBeacon: vi.fn().mockReturnValue(true) });
    void writeConsent('granted');
    const stop = installClient();
    track({ name: 'navigation', route: '/people' });
    window.dispatchEvent(new Event('pagehide'));
    expect(fetch).toHaveBeenCalledTimes(1);
    const call = fetch.mock.calls[0] as unknown as [string, RequestInit];
    expect(call[1].credentials).toBe('omit');
    expect(call[1].keepalive).toBe(true);
    stop();
  });

  it('sends nothing before an explicit grant', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    track({ name: 'process_run_started' });
    await flush();
    expect(fetch).not.toHaveBeenCalled();
    expect(readConsent()).toBe('unknown');
  });

  it('sends one batch after granting, with no traceparent or credentials', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    void writeConsent('granted');
    setCurrentRoute('/runs/$id');
    track({ name: 'navigation' });
    await flush();
    expect(fetch).toHaveBeenCalledTimes(1);
    const call = fetch.mock.calls[0] as unknown as [string, RequestInit];
    expect(call[0]).toBe('/api/telemetry/rum');
    expect(call[1].headers).toEqual({ 'Content-Type': 'application/json' });
    expect(call[1].credentials).toBe('omit');
    const events = sentEvents(fetch);
    expect(events).toHaveLength(1);
    expect(events[0]).toMatchObject({ name: 'navigation', route: '/runs/$id' });
    expect(events[0]?.occurred_at).toEqual(expect.any(Number));
  });

  it('drops everything again when consent is denied', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    void writeConsent('granted');
    void writeConsent('denied');
    track({ name: 'process_run_started' });
    await flush();
    expect(fetch).not.toHaveBeenCalled();
  });
});

describe('API failures', () => {
  it('reports a network failure as status 0 with only the resource route', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    void writeConsent('granted');
    reportApiFailure('GET', '/api/people/123?expand=grants', new TypeError('Failed to fetch'));
    await flush();
    expect(sentEvents(fetch)[0]).toMatchObject({
      name: 'api_failure',
      route: '/api/people/*',
      status: 0,
    });
  });

  it('does not report a caller-cancelled request', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    void writeConsent('granted');
    const abort = new Error('cancelled');
    abort.name = 'AbortError';
    reportApiFailure('GET', '/api/runs', abort);
    await flush();
    expect(fetch).not.toHaveBeenCalled();
  });

  it('keeps the HTTP status, code and trace id of an ApiError', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    void writeConsent('granted');
    class ApiError extends Error {
      status = 503;
      code = 'source_unavailable';
      traceId = '4bf92f3577b34da6a3ce929d0e0e4736';
      constructor() {
        super('server said no');
        this.name = 'ApiError';
      }
    }
    reportApiFailure('POST', '/api/runs/8/start', new ApiError());
    await flush();
    expect(sentEvents(fetch)[0]).toMatchObject({
      name: 'api_failure',
      route: '/api/runs/*',
      status: 503,
      code: 'source_unavailable',
      trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
    });
  });
});

describe('installation', () => {
  it('starts only on granted and emits each resolved route once', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    const router = fakeRouter('/');
    installTelemetry(router as unknown as AnyRouter);
    router.resolve('/people/$id');
    await flush();
    expect(fetch).not.toHaveBeenCalled();

    void writeConsent('granted');
    await flush();
    expect(sentEvents(fetch).at(-1)).toMatchObject({ name: 'navigation', route: '/people/$id' });

    router.resolve('/people/$id');
    await flush();
    expect(fetch).toHaveBeenCalledTimes(1);

    router.resolve('/runs/$id');
    await flush();
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(sentEvents(fetch, 1)[0]).toMatchObject({ name: 'navigation', route: '/runs/$id' });
  });
});

describe('JS errors', () => {
  it('captures an asset error only after consent, without private error or URL data', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    const stop = startErrors();
    const dispatchError = () =>
      window.dispatchEvent(
        new ErrorEvent('error', {
          message: 'private error message',
          filename:
            'https://test-user:test-password@urm.example/assets/index-abc.js?token=private-query',
          lineno: 17,
          colno: 42,
          error: new TypeError('private error message'),
        }),
      );
    dispatchError();
    await flush();
    expect(fetch).not.toHaveBeenCalled();

    void writeConsent('granted');
    dispatchError();
    stop();
    await flush();
    expect(fetch).toHaveBeenCalledTimes(1);
    const call = fetch.mock.calls[0] as unknown as [string, RequestInit];
    expect(call[0]).toBe(RUM_ENDPOINT);
    expect(call[1].credentials).toBe('omit');
    expect(call[1].headers).toEqual({ 'Content-Type': 'application/json' });
    expect(sentEvents(fetch)).toHaveLength(1);
    const event = sentEvents(fetch)[0];
    expect(event).toMatchObject({
      name: 'js_error',
      error: 'TypeError',
      source: 'index-abc.js',
      line: 17,
      column: 42,
    });
    expect(event?.fingerprint).toMatch(/^[0-9a-f]{8}$/);
    const body = JSON.stringify(sentBody(fetch));
    for (const privateValue of [
      'private error message',
      'https://',
      'urm.example',
      '/assets/',
      'test-user',
      'test-password',
      'private-query',
    ]) {
      expect(body).not.toContain(privateValue);
    }
  });
});

describe('Web Vitals ratings', () => {
  it('uses the web-vitals thresholds', () => {
    expect(ratingFor('lcp', 2500)).toBe('good');
    expect(ratingFor('lcp', 2501)).toBe('needs_improvement');
    expect(ratingFor('lcp', 4001)).toBe('poor');
    expect(ratingFor('cls', 0.25)).toBe('needs_improvement');
    expect(ratingFor('inp', 501)).toBe('poor');
    expect(ratingFor('ttfb', 800)).toBe('good');
  });
});

describe('consent storage', () => {
  it('keeps the documented localStorage key', () => {
    void writeConsent('granted');
    expect(window.localStorage.getItem(CONSENT_STORAGE_KEY)).toBe('granted');
  });
});

describe('account consent hydration', () => {
  it('resolves a server grant and a server denial', async () => {
    let answer = 'granted';
    const fetch = preferenceFetch(() => jsonResponse({ consent: answer }));
    vi.stubGlobal('fetch', fetch);

    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    await vi.waitFor(() => {
      expect(readConsent()).toBe('granted');
    });

    answer = 'denied';
    applyConsentIdentity({ kind: 'account', subject: 'bob' });
    await vi.waitFor(() => {
      expect(readConsent()).toBe('denied');
    });
  });

  it('lets the server value win over a conflicting local value without a PUT', async () => {
    window.localStorage.setItem(CONSENT_STORAGE_KEY, 'granted');
    const fetch = preferenceFetch(() => jsonResponse({ consent: 'denied' }));
    vi.stubGlobal('fetch', fetch);

    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    await vi.waitFor(() => {
      expect(readConsent()).toBe('denied');
    });

    expect(fetch.mock.calls.some((call) => call[1]?.method === 'PUT')).toBe(false);
  });

  it('seeds an unset server from the local value and emits only after the PUT succeeds', async () => {
    window.localStorage.setItem(CONSENT_STORAGE_KEY, 'granted');
    let resolvePut: ((response: Response) => void) | undefined;
    const put = new Promise<Response>((resolve) => {
      resolvePut = resolve;
    });
    const fetch = preferenceFetch((method) =>
      method === 'GET' ? jsonResponse({ consent: null }) : put,
    );
    vi.stubGlobal('fetch', fetch);

    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    await vi.waitFor(() => {
      expect(fetch.mock.calls.some((call) => call[1]?.method === 'PUT')).toBe(true);
    });
    track({ name: 'process_run_started' });
    await flush();
    expect(readConsent()).toBe('unknown');
    expect(rumCalls(fetch)).toHaveLength(0);
    expect(window.localStorage.getItem(CONSENT_STORAGE_KEY)).toBe('granted');

    resolvePut?.(jsonResponse({ consent: 'granted' }));
    await vi.waitFor(() => {
      expect(readConsent()).toBe('granted');
    });
  });

  it('stays unknown and emits nothing when loading fails', async () => {
    const fetch = preferenceFetch(() => jsonResponse({}, 500));
    vi.stubGlobal('fetch', fetch);

    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    await vi.waitFor(() => {
      expect(fetch).toHaveBeenCalled();
    });
    await vi.waitFor(() => {
      expect(readConsent()).toBe('unknown');
    });
    track({ name: 'process_run_started' });
    await flush();
    expect(rumCalls(fetch)).toHaveLength(0);
  });

  it('never reuses the previous account value during a switch', async () => {
    let gets = 0;
    const fetch = preferenceFetch(() => {
      gets += 1;
      return jsonResponse({ consent: gets === 1 ? 'granted' : 'denied' });
    });
    vi.stubGlobal('fetch', fetch);

    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    await vi.waitFor(() => {
      expect(readConsent()).toBe('granted');
    });

    applyConsentIdentity({ kind: 'account', subject: 'bob' });
    expect(readConsent()).toBe('unknown');
    await vi.waitFor(() => {
      expect(readConsent()).toBe('denied');
    });
  });

  it('reads only the browser key after logout and never copies the account value there', async () => {
    const fetch = preferenceFetch(() => jsonResponse({ consent: 'granted' }));
    vi.stubGlobal('fetch', fetch);

    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    await vi.waitFor(() => {
      expect(readConsent()).toBe('granted');
    });
    expect(window.localStorage.getItem(CONSENT_STORAGE_KEY)).toBeNull();

    applyConsentIdentity({ kind: 'anonymous' });
    expect(readConsent()).toBe('unknown');
  });

  it('stays unknown and emits nothing when saving a decision fails', async () => {
    const fetch = preferenceFetch((method) =>
      method === 'GET' ? jsonResponse({ consent: 'granted' }) : jsonResponse({}, 500),
    );
    vi.stubGlobal('fetch', fetch);

    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    await vi.waitFor(() => {
      expect(readConsent()).toBe('granted');
    });
    await writeConsent('denied');
    await vi.waitFor(() => {
      expect(readConsent()).toBe('unknown');
    });
    track({ name: 'process_run_started' });
    await flush();
    expect(rumCalls(fetch)).toHaveLength(0);
  });

  it('clears the queue and stops sending immediately on revoke', async () => {
    const fetch = fetchMock();
    vi.stubGlobal('fetch', fetch);
    const router = fakeRouter('__root__');
    installTelemetry(router as unknown as AnyRouter);

    void writeConsent('granted');
    track({ name: 'process_run_started' });
    void writeConsent('denied');
    void writeConsent('granted');
    await flush();
    expect(fetch).not.toHaveBeenCalled();
  });
});

describe('anonymous consent', () => {
  it('writes and reads both decisions locally', async () => {
    applyConsentIdentity({ kind: 'anonymous' });
    await writeConsent('granted');
    expect(readConsent()).toBe('granted');
    await writeConsent('denied');
    expect(readConsent()).toBe('denied');
    expect(window.localStorage.getItem(CONSENT_STORAGE_KEY)).toBe('denied');
  });

  it('follows the storage event of another tab', () => {
    const stop = installConsentStorageSync();
    applyConsentIdentity({ kind: 'anonymous' });
    expect(readConsent()).toBe('unknown');

    window.localStorage.setItem(CONSENT_STORAGE_KEY, 'denied');
    window.dispatchEvent(new StorageEvent('storage', { key: CONSENT_STORAGE_KEY }));
    expect(readConsent()).toBe('denied');
    stop();
  });
});

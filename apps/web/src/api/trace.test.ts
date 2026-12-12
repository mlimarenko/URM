import { afterEach, describe, expect, it, vi } from 'vitest';
import { api } from './index';
import { ApiError, request } from './http';
import { newTraceparent, responseTraceId, traceHeaders, traceIdOf } from './trace';

const TRACEPARENT = /^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/;

afterEach(() => vi.unstubAllGlobals());

describe('W3C trace context', () => {
  it('generates a well-formed sampled traceparent', () => {
    const value = newTraceparent();
    expect(value).toMatch(TRACEPARENT);
    expect(traceIdOf(value)).toBe(value.split('-')[1]);
  });

  it('generates a distinct trace id per request', () => {
    expect(traceIdOf(newTraceparent())).not.toBe(traceIdOf(newTraceparent()));
  });

  it('ignores a malformed traceparent', () => {
    for (const invalid of [null, '', '00-1-2-3', 'ff-'.padEnd(35, 'a'), '00-' + 'a'.repeat(32)])
      expect(traceIdOf(invalid)).toBeUndefined();
  });

  it('reads the server trace id from the response header', () => {
    const traceparent = '00-' + 'b'.repeat(32) + '-' + 'c'.repeat(16) + '-01';
    const response = new Response(null, { headers: { traceparent } });
    expect(responseTraceId(response)).toBe('b'.repeat(32));
  });

  it('sends traceparent with every API request and keeps the trace id on failure', async () => {
    const responseTraceparent = '00-' + 'd'.repeat(32) + '-' + 'e'.repeat(16) + '-01';
    let sentHeaders: HeadersInit | undefined;
    const fetch = vi
      .fn<(url: RequestInfo | URL, init?: RequestInit) => Promise<Response>>()
      .mockImplementation((_url, init) => {
        sentHeaders = init?.headers;
        return Promise.resolve(
          new Response('server failed', {
            status: 503,
            headers: { traceparent: responseTraceparent },
          }),
        );
      });
    vi.stubGlobal('fetch', fetch);

    const error = await request('/health').catch((reason: unknown) => reason);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).traceId).toBe('d'.repeat(32));
    expect(new Headers(sentHeaders).get('traceparent')).toMatch(TRACEPARENT);
  });

  it('uses one fresh traceparent per header snapshot', () => {
    expect(traceHeaders()).not.toEqual(traceHeaders());
  });

  it('traces the unauthenticated /version request too', async () => {
    let sent: HeadersInit | undefined;
    const fetch = vi
      .fn<(url: RequestInfo | URL, init?: RequestInit) => Promise<Response>>()
      .mockImplementation((_url, init) => {
        sent = init?.headers;
        return Promise.resolve(
          Response.json({ name: 'urm-api', version: '1.0.0', revision: null, built_at: null }),
        );
      });
    vi.stubGlobal('fetch', fetch);

    const version = await api.getVersion();
    expect(version.name).toBe('urm-api');
    expect(new Headers(sent).get('traceparent')).toMatch(TRACEPARENT);
  });
});

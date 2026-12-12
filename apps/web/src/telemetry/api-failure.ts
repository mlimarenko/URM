/**
 * API failure attribution from the single HTTP owner (`api/http.ts`).
 * Only the response status, backend error code and request trace id travel;
 * paths are collapsed to `/api/<resource>/*` and messages are dropped.
 */
import { track } from './client';
import { normalizeApiRoute, sanitizeToken, validTraceId } from './taxonomy';

interface FailureFields {
  status: number;
  code?: string | undefined;
  trace_id?: string | undefined;
}

/** `ApiError` without importing the HTTP module back (no import cycle). */
function failureFields(error: unknown): FailureFields {
  if (error !== null && typeof error === 'object') {
    const candidate = error as {
      name?: unknown;
      status?: unknown;
      code?: unknown;
      traceId?: unknown;
    };
    if (
      typeof candidate.status === 'number' &&
      'traceId' in candidate &&
      Number.isInteger(candidate.status) &&
      candidate.status >= 0 &&
      candidate.status <= 65_535
    ) {
      return {
        status: candidate.status,
        code: typeof candidate.code === 'string' ? sanitizeToken(candidate.code, 64) : undefined,
        trace_id:
          typeof candidate.traceId === 'string' ? validTraceId(candidate.traceId) : undefined,
      };
    }
  }
  // TypeError, network refusal or an unknown throw: no HTTP response exists.
  return { status: 0 };
}

/** A caller-cancelled request is not a product failure and is never reported. */
function isAbort(error: unknown): boolean {
  if (error === null || typeof error !== 'object') return false;
  const candidate = error as { name?: unknown };
  return candidate.name === 'AbortError';
}

export function reportApiFailure(_method: string, path: string, error: unknown): void {
  if (isAbort(error)) return;
  // The taxonomy intentionally has no method field; the parameter stays so the
  // call site names the request that failed.
  try {
    const fields = failureFields(error);
    track({
      name: 'api_failure',
      route: normalizeApiRoute(path),
      status: fields.status,
      code: fields.code,
      trace_id: fields.trace_id,
    });
  } catch {
    // Never mask the original request failure.
  }
}

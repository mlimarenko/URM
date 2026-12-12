/**
 * Event taxonomy, route normalisation and value sanitising shared by every
 * producer. The wire contract is `POST /api/telemetry/rum`; the names and field
 * set here are the only ones the API accepts.
 */

type TelemetryEventName =
  'web_vital' | 'js_error' | 'api_failure' | 'navigation' | 'process_run_started';

export type WebVitalMetric = 'lcp' | 'cls' | 'inp' | 'fcp' | 'ttfb';
export type WebVitalRating = 'good' | 'needs_improvement' | 'poor';

export interface TelemetryEvent {
  name: TelemetryEventName;
  /** Router template (`/people/$id`) or `/api/<resource>` for API failures. */
  route?: string | undefined;
  metric?: WebVitalMetric | undefined;
  value?: number | undefined;
  rating?: WebVitalRating | undefined;
  /** HTTP status; `0` is a network failure without a response. */
  status?: number | undefined;
  code?: string | undefined;
  /** Error class name only: never a message or a stack. */
  error?: string | undefined;
  fingerprint?: string | undefined;
  /** Resource basename only: never a URL or a path. */
  source?: string | undefined;
  line?: number | undefined;
  column?: number | undefined;
  /** W3C trace id of the API request this failure belongs to. */
  trace_id?: string | undefined;
  occurred_at?: number | undefined;
}

export type TelemetryEventInput = Omit<TelemetryEvent, 'occurred_at'>;

const RESOURCE_TOKEN = /[^A-Za-z0-9._-]/g;
const TOKEN = /[^A-Za-z0-9._+-]/g;
const ROUTE_SEGMENT = /[^A-Za-z0-9._$-*]/g;
const TRACE_ID = /^[0-9a-f]{32}$/;
const SOURCE_NAME = /^[A-Za-z0-9._-]{1,128}$/;

/** Keep only token characters; the API rejects the whole batch on a stray one. */
export function sanitizeToken(value: string, max: number): string {
  return value.replace(TOKEN, '').slice(0, max);
}

/**
 * `/api/people/{id}/grants?tab=access` becomes `/api/people/*`. Only the
 * resource segment survives; query strings, ids and deeper paths never reach
 * the analytics store.
 */
export function normalizeApiRoute(path: string): string {
  const beforeQuery = path.split('?')[0] ?? '';
  const segments = beforeQuery.split('/').filter((segment) => segment.length > 0);
  if (segments[0] !== 'api') return '/api';
  const resource = (segments[1] ?? '').replace(RESOURCE_TOKEN, '');
  if (!resource) return '/api';
  return segments.length > 2 ? `/api/${resource}/*` : `/api/${resource}`;
}

/**
 * Last resolved route id that is a template, ignoring TanStack's `__root__`.
 * Route ids already carry `$param` placeholders; concrete ids never do.
 */
export function routeFromMatches(
  matches: readonly { readonly routeId?: string | undefined }[],
): string | undefined {
  for (let index = matches.length - 1; index >= 0; index -= 1) {
    const route = sanitizeRoute(matches[index]?.routeId);
    if (route) return route;
  }
  return undefined;
}

/** A safe UI route template, or `undefined` when the value is not one. */
export function sanitizeRoute(routeId: string | undefined): string | undefined {
  if (!routeId || routeId === '__root__' || !routeId.startsWith('/')) return undefined;
  if (routeId === '/') return '/';
  if (routeId.includes('?') || routeId.includes('#') || routeId.includes('//')) return undefined;
  const segments = routeId
    .split('/')
    .slice(1)
    .map((segment) => segment.replace(ROUTE_SEGMENT, '').slice(0, 64));
  if (segments.some((segment) => segment.length === 0 || segment === '.' || segment === '..')) {
    return undefined;
  }
  const route = segments.length === 0 ? '/' : `/${segments.join('/')}`;
  return route.length <= 200 ? route : undefined;
}

/** Deterministic eight-hex FNV-1a of the error class and its first frame. */
export function errorFingerprint(
  name: string,
  source: string | undefined,
  line: number | undefined,
  column: number | undefined,
): string {
  const input = `${name}|${source ?? ''}|${line === undefined ? '' : String(line)}|${
    column === undefined ? '' : String(column)
  }`;
  let hash = 0x811c9dc5;
  for (let index = 0; index < input.length; index += 1) {
    hash ^= input.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(16).padStart(8, '0');
}

/** Resource basenames only: a URL, path or query never matches this guard. */
export function sourceBasename(filename: string | undefined): string | undefined {
  if (!filename) return undefined;
  const clean = filename.split(/[?#]/)[0] ?? '';
  const base = clean.split(/[\\/]/).at(-1);
  return base && SOURCE_NAME.test(base) ? base : undefined;
}

export function validTraceId(value: string | undefined): string | undefined {
  return value && TRACE_ID.test(value) ? value : undefined;
}

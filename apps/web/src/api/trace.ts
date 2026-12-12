// W3C trace context клиента: один traceparent на запрос, trace id — в ошибках.
// Браузер всегда помечает свой trace как sampled: решение о выборке принимает
// источник, а серверный ParentBased sampler не отбрасывает готовый UI-trace.

const TRACEPARENT_HEADER = 'traceparent';
const VERSION = '00';
const SAMPLED = '01';

function randomHex(bytes: number): string {
  const buffer = new Uint8Array(bytes);
  crypto.getRandomValues(buffer);
  return Array.from(buffer, (value) => value.toString(16).padStart(2, '0')).join('');
}

/** Новый W3C traceparent: version-trace_id-parent_id-flags. */
export function newTraceparent(): string {
  const traceId = randomHex(16);
  // trace_id и parent_id не могут быть нулевыми по W3C Trace Context.
  if (/^0+$/.test(traceId)) return newTraceparent();
  return `${VERSION}-${traceId}-${randomHex(8)}-${SAMPLED}`;
}

export function traceIdOf(traceparent: string | null | undefined): string | undefined {
  if (!traceparent) return undefined;
  const match = /^[0-9a-f]{2}-([0-9a-f]{32})-[0-9a-f]{16}-[0-9a-f]{2}$/.exec(traceparent.trim());
  return match?.[1];
}

/** traceparent из ответа API: trace id серверного span того же запроса. */
export function responseTraceId(response: Response): string | undefined {
  return traceIdOf(response.headers.get(TRACEPARENT_HEADER));
}

export function traceHeaders(): Record<string, string> {
  return { [TRACEPARENT_HEADER]: newTraceparent() };
}

/**
 * Operator telemetry gate.
 *
 * Fetches `GET /api/telemetry/config` (`{ enabled: boolean }`). Failure or an
 * invalid response keeps collection off.
 */
export type Consent = 'unknown' | 'granted' | 'denied';

const CONFIG_ENDPOINT = '/api/telemetry/config';

const listeners = new Set<() => void>();
let consent: Consent = 'unknown';
let loaded = false;
let request: Promise<void> | undefined;

function notify(): void {
  for (const listener of listeners) listener();
}

export function readConsent(): Consent {
  return consent;
}

export function subscribeConsent(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function loadTelemetryConfig(): Promise<void> {
  if (loaded) return Promise.resolve();
  request ??= (async () => {
    try {
      const response = await fetch(CONFIG_ENDPOINT, {
        method: 'GET',
        credentials: 'omit',
        cache: 'no-store',
        referrerPolicy: 'no-referrer',
      });
      if (!response.ok) throw new Error(`telemetry config failed: ${String(response.status)}`);
      const payload = (await response.json()) as { enabled?: unknown };
      if (typeof payload.enabled !== 'boolean') throw new Error('invalid telemetry config');
      consent = payload.enabled ? 'granted' : 'denied';
    } catch {
      consent = 'denied';
    }
    loaded = true;
    request = undefined;
    notify();
  })();
  return request;
}

/** Test-only reset for the cached deployment telemetry configuration. */
export function resetConsentStore(): void {
  consent = 'unknown';
  loaded = false;
  request = undefined;
}

/**
 * Consent-gated RUM spool. Batches are plain JSON `POST`s to the public
 * ingestion endpoint: deliberately no `traceparent`, because analytics traffic
 * must not create Tempo noise, and no cookies (`credentials: 'omit'`).
 *
 * Nothing here throws: telemetry loss is always preferable to breaking the UI.
 */
import { readConsent } from './consent';
import { RELEASE } from './release';
import {
  sanitizeRoute,
  sanitizeToken,
  type TelemetryEvent,
  type TelemetryEventInput,
} from './taxonomy';

const RUM_ENDPOINT = '/api/telemetry/rum';
const FLUSH_INTERVAL_MS = 15_000;
const MAX_BATCH_EVENTS = 20;

const SESSION_STORAGE_KEY = 'urm.telemetry.session';
const SESSION_PATTERN = /^[0-9a-f]{16}$/;

let queue: TelemetryEvent[] = [];
let timer: number | undefined;
let pagehideBound = false;
let currentRoute: string | undefined;
let session: string | undefined;

/** `track` uses the last resolved router template when the caller omits one. */
export function setCurrentRoute(route: string | undefined): void {
  currentRoute = route ? sanitizeRoute(route) : undefined;
}

function releaseId(): string {
  return sanitizeToken(RELEASE, 64) || 'dev';
}

function randomHex(length: number): string {
  const buffer = new Uint8Array(length / 2);
  crypto.getRandomValues(buffer);
  return Array.from(buffer, (value) => value.toString(16).padStart(2, '0')).join('');
}

function sessionId(): string {
  if (session && SESSION_PATTERN.test(session)) return session;
  try {
    const stored = window.sessionStorage.getItem(SESSION_STORAGE_KEY);
    if (stored && SESSION_PATTERN.test(stored)) {
      session = stored;
      return stored;
    }
  } catch {
    // No session storage: one tab-scoped id in memory is enough.
  }
  session = randomHex(16);
  try {
    window.sessionStorage.setItem(SESSION_STORAGE_KEY, session);
  } catch {
    // Ignored for the same reason.
  }
  return session;
}

function payload(events: TelemetryEvent[]): string {
  return JSON.stringify({ release: releaseId(), session: sessionId(), events });
}

function ensureTimer(): void {
  if (timer !== undefined || typeof window === 'undefined') return;
  timer = window.setInterval(() => {
    void flush();
  }, FLUSH_INTERVAL_MS);
}

function clearTimer(): void {
  if (timer === undefined) return;
  window.clearInterval(timer);
  timer = undefined;
}

async function post(events: TelemetryEvent[]): Promise<void> {
  try {
    await fetch(RUM_ENDPOINT, {
      method: 'POST',
      credentials: 'omit',
      headers: { 'Content-Type': 'application/json' },
      body: payload(events),
      keepalive: true,
    });
  } catch {
    // 4xx/5xx and network refusals are not retried: the next batch is fresh.
  }
}

/** Sends one batch now. Empty queues and non-granted consent are no-ops. */
export async function flush(): Promise<void> {
  if (typeof window === 'undefined' || readConsent() !== 'granted') return;
  const batch = queue.splice(0, MAX_BATCH_EVENTS);
  if (batch.length === 0) return;
  await post(batch);
}

/** Enqueues one event; without consent this is a complete no-op. */
export function track(input: TelemetryEventInput): void {
  try {
    if (typeof window === 'undefined' || readConsent() !== 'granted') return;
    const route = input.route === undefined ? currentRoute : sanitizeRoute(input.route);
    const event: TelemetryEvent = {
      ...input,
      route,
      occurred_at: Date.now(),
    };
    queue.push(event);
    ensureTimer();
    if (queue.length >= MAX_BATCH_EVENTS) void flush();
  } catch {
    // A malformed event must never surface in the product UI.
  }
}

function onPageHide(): void {
  try {
    if (readConsent() !== 'granted' || queue.length === 0) return;
    const batch = queue.splice(0, MAX_BATCH_EVENTS);
    const body = payload(batch);
    // sendBeacon always includes credentials; keep unload batches anonymous.
    void fetch(RUM_ENDPOINT, {
      method: 'POST',
      credentials: 'omit',
      headers: { 'Content-Type': 'application/json' },
      body,
      keepalive: true,
    }).catch(() => undefined);
  } catch {
    // Unload telemetry is best-effort by definition.
  }
}

/** Starts the 15-second flusher and the unload beacon; returns a stop handle. */
export function installClient(): () => void {
  if (typeof window === 'undefined') return () => undefined;
  ensureTimer();
  if (!pagehideBound) {
    window.addEventListener('pagehide', onPageHide);
    pagehideBound = true;
  }
  return () => {
    clearTimer();
    if (pagehideBound) {
      window.removeEventListener('pagehide', onPageHide);
      pagehideBound = false;
    }
    queue = [];
  };
}

/** Test-only reset; `installTelemetry` owns the production lifecycle. */
export function resetClient(): void {
  clearTimer();
  if (typeof window !== 'undefined' && pagehideBound) {
    window.removeEventListener('pagehide', onPageHide);
  }
  pagehideBound = false;
  queue = [];
  currentRoute = undefined;
  session = undefined;
}

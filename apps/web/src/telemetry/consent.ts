/**
 * Telemetry consent state machine.
 *
 * Signed-out visitors keep their decision in `localStorage`; a signed-in
 * principal keeps it in the account preference so it follows them across
 * devices. Account values never enter the browser key: a later logout or an
 * account switch therefore cannot inherit somebody else's decision.
 *
 * Nothing emits until the state is `ready` and the resolved consent is
 * `granted`. The RUM client reads `readConsent()` before every send, and the
 * installer reacts to the store to start or stop observers.
 */
import { useSyncExternalStore } from 'react';

/** Product analytics consent; nothing is sent until it is explicitly granted. */
export type Consent = 'unknown' | 'granted' | 'denied';

/** A decision the user can make, as opposed to the unresolved `unknown`. */
export type ConsentDecision = Exclude<Consent, 'unknown'>;

type ConsentScope = 'anonymous' | 'account';

type ConsentStatus = 'loading' | 'ready' | 'error';

type ConsentFailure = 'load' | 'save' | null;

export interface ConsentSnapshot {
  status: ConsentStatus;
  scope: ConsentScope;
  consent: Consent;
  pending: boolean;
  subject: string | null;
  failure: ConsentFailure;
}

/** The identity the session provider has settled on. */
export type ConsentIdentity =
  | { kind: 'pending' }
  | { kind: 'anonymous' }
  | { kind: 'account'; subject: string }
  | { kind: 'failure' };

export const CONSENT_STORAGE_KEY = 'urm.telemetry.consent';

const PREFERENCE_ENDPOINT = '/api/me/preferences/telemetry-consent';

const listeners = new Set<() => void>();

const emptySnapshot = (): ConsentSnapshot => ({
  status: 'loading',
  scope: 'anonymous',
  consent: 'unknown',
  pending: false,
  subject: null,
  failure: null,
});

let snapshot: ConsentSnapshot = emptySnapshot();
let generation = 0;
let controller: AbortController | undefined;
let pendingWrite: { decision: ConsentDecision; seed: boolean } | undefined;

function sameSnapshot(a: ConsentSnapshot, b: ConsentSnapshot): boolean {
  return (
    a.status === b.status &&
    a.scope === b.scope &&
    a.consent === b.consent &&
    a.pending === b.pending &&
    a.subject === b.subject &&
    a.failure === b.failure
  );
}

function publish(patch: Partial<ConsentSnapshot>): void {
  const next = { ...snapshot, ...patch };
  if (sameSnapshot(snapshot, next)) return;
  snapshot = next;
  for (const listener of listeners) listener();
}

function readLocalConsent(): Consent {
  if (typeof window === 'undefined') return 'unknown';
  try {
    const stored = window.localStorage.getItem(CONSENT_STORAGE_KEY);
    return stored === 'granted' || stored === 'denied' ? stored : 'unknown';
  } catch {
    return 'unknown';
  }
}

function writeLocalConsent(next: ConsentDecision): boolean {
  try {
    window.localStorage.setItem(CONSENT_STORAGE_KEY, next);
    return true;
  } catch {
    return false;
  }
}

/** A storage refusal reads as `unknown`: the prompt is safer than an error. */
export function readConsent(): Consent {
  if (snapshot.status !== 'ready') return 'unknown';
  return snapshot.consent;
}

function getConsentSnapshot(): ConsentSnapshot {
  return snapshot;
}

export function subscribeConsent(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useConsentState(): ConsentSnapshot {
  return useSyncExternalStore(subscribeConsent, getConsentSnapshot);
}

function cancelInFlight(): void {
  generation += 1;
  controller?.abort();
  controller = undefined;
}

function parseServerConsent(value: unknown): Consent | 'invalid' | null {
  if (value === null || value === undefined) return null;
  if (value === 'granted' || value === 'denied') return value;
  return 'invalid';
}

async function putConsent(
  subject: string,
  decision: ConsentDecision,
  seed: boolean,
): Promise<void> {
  cancelInFlight();
  const ticket = generation;
  const abort = new AbortController();
  controller = abort;
  pendingWrite = { decision, seed };
  if (seed) {
    publish({
      status: 'loading',
      scope: 'account',
      subject,
      consent: 'unknown',
      pending: true,
      failure: null,
    });
  } else if (decision === 'denied') {
    // Revocation takes effect in memory before the network call: the subscriber
    // stops observers and drops the queue synchronously.
    publish({ status: 'ready', consent: 'denied', pending: true, failure: null });
  } else {
    publish({ status: 'ready', pending: true, failure: null });
  }
  try {
    const response = await fetch(PREFERENCE_ENDPOINT, {
      method: 'PUT',
      credentials: 'same-origin',
      headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
      body: JSON.stringify({ consent: decision }),
      signal: abort.signal,
    });
    if (ticket !== generation) return;
    if (!response.ok) throw new Error(`telemetry consent save failed: ${String(response.status)}`);
    controller = undefined;
    pendingWrite = undefined;
    publish({ status: 'ready', consent: decision, pending: false, failure: null });
  } catch {
    if (ticket !== generation || abort.signal.aborted) return;
    controller = undefined;
    publish({
      status: 'error',
      consent: decision === 'denied' ? 'denied' : 'unknown',
      pending: false,
      failure: 'save',
    });
  }
}

async function loadAccount(subject: string, ticket: number): Promise<void> {
  const abort = new AbortController();
  controller = abort;
  try {
    const response = await fetch(PREFERENCE_ENDPOINT, {
      method: 'GET',
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
      signal: abort.signal,
    });
    if (ticket !== generation) return;
    if (!response.ok) throw new Error(`telemetry consent load failed: ${String(response.status)}`);
    const payload = (await response.json()) as { consent?: unknown };
    if (ticket !== generation) return;
    const server = parseServerConsent(payload.consent);
    if (server === 'invalid') throw new Error('invalid telemetry consent');
    controller = undefined;
    if (server === 'granted' || server === 'denied') {
      publish({ status: 'ready', consent: server, pending: false, failure: null });
      return;
    }
    const local = readLocalConsent();
    if (local === 'unknown') {
      publish({ status: 'ready', consent: 'unknown', pending: false, failure: null });
      return;
    }
    // Only an unset server preference may be seeded from this browser.
    await putConsent(subject, local, true);
  } catch {
    if (ticket !== generation || abort.signal.aborted) return;
    controller = undefined;
    publish({
      status: 'error',
      consent: 'unknown',
      pending: false,
      failure: 'load',
    });
  }
}

function resolveAccount(subject: string): void {
  if (
    snapshot.scope === 'account' &&
    snapshot.subject === subject &&
    (snapshot.status === 'ready' || snapshot.status === 'loading')
  ) {
    return;
  }
  cancelInFlight();
  pendingWrite = undefined;
  publish({
    status: 'loading',
    scope: 'account',
    subject,
    consent: 'unknown',
    pending: false,
    failure: null,
  });
  void loadAccount(subject, generation);
}

/** Applies the settled session result; the previous subject is cancelled. */
export function applyConsentIdentity(identity: ConsentIdentity): void {
  if (identity.kind === 'account') {
    resolveAccount(identity.subject);
    return;
  }
  cancelInFlight();
  pendingWrite = undefined;
  if (identity.kind === 'anonymous') {
    publish({
      status: 'ready',
      scope: 'anonymous',
      subject: null,
      consent: readLocalConsent(),
      pending: false,
      failure: null,
    });
  } else if (identity.kind === 'failure') {
    publish({
      status: 'error',
      scope: 'anonymous',
      subject: null,
      consent: 'unknown',
      pending: false,
      failure: 'load',
    });
  } else {
    publish({
      status: 'loading',
      scope: 'anonymous',
      subject: null,
      consent: 'unknown',
      pending: false,
      failure: null,
    });
  }
}

/**
 * Records a user decision. Account grants wait for the server; a revoke is
 * visible immediately. Anonymous choices live in this browser only.
 */
export async function writeConsent(next: ConsentDecision): Promise<void> {
  if (snapshot.scope === 'account' && snapshot.subject) {
    if (snapshot.status === 'ready' && snapshot.consent === next && !snapshot.pending) return;
    await putConsent(snapshot.subject, next, false);
    return;
  }
  if (writeLocalConsent(next)) {
    publish({
      status: 'ready',
      scope: 'anonymous',
      subject: null,
      consent: next,
      pending: false,
      failure: null,
    });
  } else {
    publish({
      status: 'error',
      scope: 'anonymous',
      subject: null,
      consent: 'unknown',
      pending: false,
      failure: 'save',
    });
  }
}

/** Retries the failed load, seed or save; error states never emit by themselves. */
export function retryConsent(): void {
  if (snapshot.status !== 'error') return;
  const subject = snapshot.subject;
  const write = pendingWrite;
  if (write && subject) {
    void putConsent(subject, write.decision, write.seed);
    return;
  }
  if (snapshot.scope === 'account' && subject) {
    resolveAccount(subject);
    return;
  }
  publish({
    status: 'ready',
    scope: 'anonymous',
    subject: null,
    consent: readLocalConsent(),
    pending: false,
    failure: null,
  });
}

/** Re-reads the browser key after another tab changed it. */
function syncAnonymousConsent(): void {
  if (snapshot.scope !== 'anonymous') return;
  publish({
    status: 'ready',
    consent: readLocalConsent(),
    pending: false,
    failure: null,
  });
}

/** Binds the cross-tab storage sync; returns an unbind handle. */
export function installConsentStorageSync(): () => void {
  if (typeof window === 'undefined') return () => undefined;
  const onStorage = (event: StorageEvent): void => {
    if (event.key === CONSENT_STORAGE_KEY) syncAnonymousConsent();
  };
  window.addEventListener('storage', onStorage);
  return () => {
    window.removeEventListener('storage', onStorage);
  };
}

/** Test-only reset; `resetTelemetry` owns the production teardown. */
export function resetConsentStore(): void {
  cancelInFlight();
  pendingWrite = undefined;
  snapshot = emptySnapshot();
  for (const listener of listeners) listener();
}

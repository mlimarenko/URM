/**
 * Wires the browser telemetry modules to consent and router state. Installed
 * once from `main.tsx`, before React renders, so the first route and the first
 * error are observable. Idempotent.
 */
import type { AnyRouter } from '@tanstack/react-router';
import { installClient, resetClient, setCurrentRoute, track } from './client';
import {
  installConsentStorageSync,
  readConsent,
  resetConsentStore,
  subscribeConsent,
} from './consent';
import { startErrors } from './errors';
import { routeFromMatches } from './taxonomy';
import { startVitals } from './vitals';

let installed = false;
let stops: (() => void)[] = [];
let unsubscribeConsent: (() => void) | undefined;
let unsubscribeStorage: (() => void) | undefined;
let unsubscribeRouter: (() => void) | undefined;
let lastNavigation: string | undefined;

function resolvedRoute(router: AnyRouter): string | undefined {
  return routeFromMatches(router.state.matches);
}

function emitNavigation(router: AnyRouter): void {
  const route = resolvedRoute(router);
  setCurrentRoute(route);
  if (!route || route === lastNavigation || readConsent() !== 'granted') return;
  lastNavigation = route;
  track({ name: 'navigation', route });
}

function startModules(router: AnyRouter): void {
  if (stops.length > 0) return;
  emitNavigation(router);
  // Vitals register their `pagehide` finalizer before the client's beacon
  // listener, so LCP/CLS/INP are queued before the last batch is sent.
  stops = [startVitals(), startErrors(), installClient()];
}

function stopModules(): void {
  for (const stop of stops.splice(0)) stop();
}

export function installTelemetry(router: AnyRouter): void {
  if (installed) return;
  installed = true;
  unsubscribeRouter = router.subscribe('onResolved', () => {
    emitNavigation(router);
  });
  const applyConsent = (): void => {
    if (readConsent() === 'granted') {
      startModules(router);
    } else {
      stopModules();
      lastNavigation = undefined;
    }
  };
  unsubscribeConsent = subscribeConsent(applyConsent);
  unsubscribeStorage = installConsentStorageSync();
  applyConsent();
}

/** Test-only teardown; production installs once for the tab's lifetime. */
export function resetTelemetry(): void {
  stopModules();
  unsubscribeConsent?.();
  unsubscribeStorage?.();
  unsubscribeRouter?.();
  unsubscribeConsent = undefined;
  unsubscribeStorage = undefined;
  unsubscribeRouter = undefined;
  installed = false;
  lastNavigation = undefined;
  resetConsentStore();
  resetClient();
}

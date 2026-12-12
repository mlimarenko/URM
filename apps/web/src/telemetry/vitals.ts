/**
 * Web Vitals from our own observers: no `web-vitals` dependency, no network.
 *
 * INP approximation: the maximum event duration that carries an `interactionId`
 * is the interaction latency the browser attributes to a user interaction; when
 * no entry has one (older engines), the maximum `event` duration is reported
 * instead. That is the max, not the spec's 98th percentile.
 */
import { track } from './client';
import type { WebVitalMetric, WebVitalRating } from './taxonomy';

interface LayoutShiftEntry extends PerformanceEntry {
  readonly value: number;
  readonly hadRecentInput: boolean;
}

interface EventTimingEntry extends PerformanceEntry {
  readonly interactionId?: number;
}

const THRESHOLDS: Record<WebVitalMetric, readonly [good: number, poor: number]> = {
  lcp: [2500, 4000],
  cls: [0.1, 0.25],
  inp: [200, 500],
  fcp: [1800, 3000],
  ttfb: [800, 1800],
};

export function ratingFor(metric: WebVitalMetric, value: number): WebVitalRating {
  const [good, poor] = THRESHOLDS[metric];
  if (value <= good) return 'good';
  return value <= poor ? 'needs_improvement' : 'poor';
}

export function startVitals(): () => void {
  if (typeof window === 'undefined' || typeof PerformanceObserver === 'undefined') {
    return () => undefined;
  }

  const observers: PerformanceObserver[] = [];
  const finalized = new Set<WebVitalMetric>();
  let lcp = 0;
  let cls = 0;
  let sawLayoutShift = false;
  let inp = 0;
  let fallbackInp = 0;

  const report = (metric: WebVitalMetric, value: number): void => {
    if (finalized.has(metric) || !Number.isFinite(value)) return;
    finalized.add(metric);
    track({ name: 'web_vital', metric, value, rating: ratingFor(metric, value) });
  };

  const observe = (type: string, handler: (entry: PerformanceEntry) => void): void => {
    try {
      const supported = PerformanceObserver.supportedEntryTypes;
      if (!supported.includes(type)) return;
      const observer = new PerformanceObserver((list) => {
        for (const entry of list.getEntries()) {
          try {
            handler(entry);
          } catch {
            // One malformed entry must not stop the observer.
          }
        }
      });
      observer.observe({ type, buffered: true });
      observers.push(observer);
    } catch {
      // Unsupported entry type: the metric simply stays unreported.
    }
  };

  observe('largest-contentful-paint', (entry) => {
    lcp = Math.max(lcp, entry.startTime);
  });
  observe('layout-shift', (entry) => {
    sawLayoutShift = true;
    const shift = entry as LayoutShiftEntry;
    if (!shift.hadRecentInput) cls += shift.value;
  });
  observe('event', (entry) => {
    const timing = entry as EventTimingEntry;
    if (timing.interactionId) inp = Math.max(inp, timing.duration);
    else fallbackInp = Math.max(fallbackInp, timing.duration);
  });
  observe('paint', (entry) => {
    if (entry.name === 'first-contentful-paint') report('fcp', entry.startTime);
  });

  try {
    const navigation = performance.getEntriesByType('navigation').at(0) as
      PerformanceNavigationTiming | undefined;
    if (navigation) report('ttfb', navigation.responseStart - navigation.startTime);
  } catch {
    // Navigation Timing is absent: TTFB stays unreported.
  }

  const finalize = (): void => {
    if (lcp > 0) report('lcp', lcp);
    if (sawLayoutShift) report('cls', cls);
    const interaction = inp > 0 ? inp : fallbackInp;
    if (interaction > 0) report('inp', interaction);
  };
  const onVisibility = (): void => {
    if (document.visibilityState === 'hidden') finalize();
  };

  document.addEventListener('visibilitychange', onVisibility);
  window.addEventListener('pagehide', finalize);

  return () => {
    for (const observer of observers) observer.disconnect();
    document.removeEventListener('visibilitychange', onVisibility);
    window.removeEventListener('pagehide', finalize);
  };
}

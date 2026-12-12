import { vi } from 'vitest';

/**
 * jsdom не реализует matchMedia, а его опрашивают ThemeProvider, оболочка
 * рабочей области и узкий инспектор. Одна фабрика MediaQueryList на все тесты.
 */
export function createMatchMedia(matches: boolean): (query: string) => MediaQueryList {
  // Deprecated addListener/removeListener are intentionally absent: jsdom does
  // not implement them and product code subscribes through addEventListener.
  return (query: string): MediaQueryList =>
    ({
      matches,
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }) as unknown as MediaQueryList;
}

/** Stub `window.matchMedia` for one test; the shared setup installs the default. */
export function stubMatchMedia(matches: boolean): void {
  vi.stubGlobal('matchMedia', createMatchMedia(matches));
}

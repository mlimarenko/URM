/// <reference types="node" />
import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import { afterEach, beforeEach, vi } from 'vitest';
import { createMatchMedia } from './match-media';

// jsdom does not implement the pointer/scroll APIs used by Radix Select.
Element.prototype.hasPointerCapture = () => false;
Element.prototype.setPointerCapture = () => undefined;
Element.prototype.releasePointerCapture = () => undefined;
Element.prototype.scrollIntoView = () => undefined;

/**
 * Node 26 отдаёт `localStorage` только с `--localstorage-file`, поэтому в jsdom
 * его нет. Подставляем совместимое хранилище в памяти.
 */
function createMemoryStorage(): Storage {
  const entries = new Map<string, string>();
  return {
    get length() {
      return entries.size;
    },
    key: (index: number) => [...entries.keys()][index] ?? null,
    getItem: (key: string) => entries.get(key) ?? null,
    setItem: (key: string, value: string) => {
      entries.set(key, value);
    },
    removeItem: (key: string) => {
      entries.delete(key);
    },
    clear: () => {
      entries.clear();
    },
  };
}

beforeEach(() => {
  vi.stubGlobal('localStorage', createMemoryStorage());
  vi.stubGlobal('matchMedia', createMatchMedia(false));
  // Radix measures its hidden checkbox input when rendered inside a native form.
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe = vi.fn();
      unobserve = vi.fn();
      disconnect = vi.fn();
    },
  );
});

afterEach(async () => {
  // Radix defers its unmount focus event. Drain it while its jsdom realm still
  // exists, rather than constructing an Event against the next file's globals.
  const hadFakeTimers = vi.isFakeTimers();
  if (!hadFakeTimers) vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  cleanup();
  await vi.runOnlyPendingTimersAsync();
  if (!hadFakeTimers) vi.useRealTimers();
  vi.unstubAllGlobals();
  document.documentElement.className = '';
  document.documentElement.removeAttribute('lang');
});

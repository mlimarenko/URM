/**
 * Uncaught error reporting: class name, resource basename and source position
 * only. Messages and stacks never leave the browser.
 */
import { track } from './client';
import { errorFingerprint, sanitizeToken, sourceBasename } from './taxonomy';

function className(value: unknown, fallback: string): string {
  if (value instanceof Error) return sanitizeToken(value.name, 128) || fallback;
  return fallback;
}

export function startErrors(): () => void {
  if (typeof window === 'undefined') return () => undefined;

  const onError = (event: ErrorEvent): void => {
    try {
      const error = className(event.error, 'Error');
      const source = sourceBasename(event.filename);
      const line = event.lineno > 0 ? event.lineno : undefined;
      const column = event.colno > 0 ? event.colno : undefined;
      track({
        name: 'js_error',
        error,
        source,
        line,
        column,
        fingerprint: errorFingerprint(error, source, line, column),
      });
    } catch {
      // Error reporting is never allowed to raise.
    }
  };

  const onRejection = (event: PromiseRejectionEvent): void => {
    try {
      const error = className(event.reason, 'UnhandledRejection');
      track({
        name: 'js_error',
        error,
        fingerprint: errorFingerprint(error, undefined, undefined, undefined),
      });
    } catch {
      // Same.
    }
  };

  window.addEventListener('error', onError);
  window.addEventListener('unhandledrejection', onRejection);
  return () => {
    window.removeEventListener('error', onError);
    window.removeEventListener('unhandledrejection', onRejection);
  };
}

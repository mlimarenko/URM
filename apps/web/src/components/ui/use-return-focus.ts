import { useRef } from 'react';

/** Radix focus-scope callbacks received by the overlay content. */
type FocusScopeHandler = (event: Event) => void;

/**
 * Focus return for a controlled overlay. Such overlays open without a trigger,
 * so Radix has no element to restore focus to. Capture the opener when the
 * content auto-focuses and restore it on close, unless the caller already
 * prevented the close focus event.
 */
export function useReturnFocus(
  onOpenAutoFocus?: FocusScopeHandler,
  onCloseAutoFocus?: FocusScopeHandler,
): {
  onOpenAutoFocus: FocusScopeHandler;
  onCloseAutoFocus: FocusScopeHandler;
} {
  const opener = useRef<HTMLElement | null>(null);
  return {
    onOpenAutoFocus: (event) => {
      opener.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      onOpenAutoFocus?.(event);
    },
    onCloseAutoFocus: (event) => {
      onCloseAutoFocus?.(event);
      if (event.defaultPrevented) return;
      event.preventDefault();
      if (opener.current?.isConnected) opener.current.focus();
    },
  };
}

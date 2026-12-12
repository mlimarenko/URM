import { useEffect, useRef } from 'react';

/**
 * While a pointer owns the drag, listens for its move/up/cancel on the window.
 * Other pointers cannot move or release it; blur also ends it. Both callbacks are read
 * through refs, so a caller may pass fresh closures each render without
 * restarting the listeners.
 */
export function useWindowPointerDrag(
  pointerId: number | null,
  onMove: (event: PointerEvent) => void,
  onEnd: () => void,
): void {
  const moveRef = useRef(onMove);
  const endRef = useRef(onEnd);
  useEffect(() => {
    moveRef.current = onMove;
    endRef.current = onEnd;
  });
  useEffect(() => {
    if (pointerId === null) return;
    let ended = false;
    const handleMove = (event: PointerEvent): void => {
      if (!ended && event.pointerId === pointerId) moveRef.current(event);
    };
    const handleEnd = (): void => {
      if (ended) return;
      ended = true;
      endRef.current();
    };
    const handleRelease = (event: PointerEvent): void => {
      if (event.pointerId === pointerId) handleEnd();
    };
    window.addEventListener('pointermove', handleMove);
    window.addEventListener('pointerup', handleRelease);
    window.addEventListener('pointercancel', handleRelease);
    window.addEventListener('blur', handleEnd);
    return () => {
      window.removeEventListener('pointermove', handleMove);
      window.removeEventListener('pointerup', handleRelease);
      window.removeEventListener('pointercancel', handleRelease);
      window.removeEventListener('blur', handleEnd);
    };
  }, [pointerId]);
}

import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from 'react';
import type { Point } from '../model/types';

interface GestureOptions {
  panBy: (dx: number, dy: number) => void;
  zoomAt: (factor: number, clientX: number, clientY: number) => void;
  onPinchStart: () => void;
  onBlankClick: () => void;
}

type Gesture = { kind: 'pan'; pointerId: number; point: Point; moved: boolean } | { kind: 'pinch' };

function measurePair(points: ReadonlyMap<number, Point>) {
  const [first, second] = points.values();
  if (!first || !second) return null;
  return {
    x: (first.x + second.x) / 2,
    y: (first.y + second.y) / 2,
    distance: Math.hypot(second.x - first.x, second.y - first.y),
  };
}

/** One camera gesture owns the active pointers; a pinch never edits the graph. */
export function useCanvasGesture({ panBy, zoomAt, onPinchStart, onBlankClick }: GestureOptions) {
  const touches = useRef(new Map<number, Point>());
  const gesture = useRef<Gesture | null>(null);
  const [active, setActive] = useState(false);

  useEffect(() => {
    const reset = () => {
      touches.current.clear();
      gesture.current = null;
      setActive(false);
    };
    const move = (event: PointerEvent) => {
      const previous = measurePair(touches.current);
      const tracked = touches.current.has(event.pointerId);
      const point = { x: event.clientX, y: event.clientY };
      if (tracked) touches.current.set(event.pointerId, point);
      const current = gesture.current;
      if (!current) return;
      if (current.kind === 'pinch') {
        const next = measurePair(touches.current);
        if (!tracked || !previous || !next) return;
        if (previous.distance > 0 && next.distance > 0) {
          zoomAt(next.distance / previous.distance, previous.x, previous.y);
        }
        panBy(next.x - previous.x, next.y - previous.y);
      } else if (current.pointerId === event.pointerId) {
        const dx = point.x - current.point.x;
        const dy = point.y - current.point.y;
        if (dx !== 0 || dy !== 0) current.moved = true;
        panBy(dx, dy);
        current.point = point;
      }
    };
    const release = (event: PointerEvent) => {
      const current = gesture.current;
      const tracked = touches.current.has(event.pointerId);
      const ownsPan = current?.kind === 'pan' && current.pointerId === event.pointerId;
      if (!tracked && !ownsPan) return;
      if (event.type === 'pointercancel') {
        reset();
        return;
      }
      touches.current.delete(event.pointerId);
      if (current?.kind === 'pinch') {
        const remaining = touches.current.entries().next().value;
        if (remaining) {
          gesture.current = {
            kind: 'pan',
            pointerId: remaining[0],
            point: remaining[1],
            moved: true,
          };
          return;
        }
      }
      if (ownsPan && !current.moved) onBlankClick();
      if (ownsPan || current?.kind === 'pinch') reset();
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', release);
    window.addEventListener('pointercancel', release);
    window.addEventListener('blur', reset);
    return () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', release);
      window.removeEventListener('pointercancel', release);
      window.removeEventListener('blur', reset);
    };
  }, [onBlankClick, panBy, zoomAt]);

  const onPointerDownCapture = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.pointerType !== 'touch') return;
    const target = event.target;
    // The edge-condition editor lives inside the world, unlike the other controls.
    if (
      target instanceof Element &&
      target.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"])')
    )
      return;
    if (gesture.current?.kind === 'pinch') {
      // A third contact cannot start another edit or replace either pinch finger.
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (
      target !== event.currentTarget &&
      !(target instanceof Element && target.closest('[data-canvas-world]'))
    )
      return;
    touches.current.set(event.pointerId, { x: event.clientX, y: event.clientY });
    if (touches.current.size < 2) return;
    onPinchStart();
    gesture.current = { kind: 'pinch' };
    setActive(true);
    event.preventDefault();
    event.stopPropagation();
  };

  const startPan = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (gesture.current) return;
    gesture.current = {
      kind: 'pan',
      pointerId: event.pointerId,
      point: { x: event.clientX, y: event.clientY },
      moved: false,
    };
    setActive(true);
  };

  return { active, startPan, onPointerDownCapture };
}

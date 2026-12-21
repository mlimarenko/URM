import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type Dispatch,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import { portOut } from '../model/edge-geometry';
import type { EditorAction } from '../model/editor-state';
import type { Point, Rect } from '../model/types';
import { useWindowPointerDrag } from './use-window-pointer-drag';

/** Pointer travel (screen px) before a port press becomes a drag. */
const DRAG_THRESHOLD = 3;

interface PendingConnection {
  pointerId: number;
  fromId: string;
  from: Point;
  to: Point;
}

interface ConnectionGesture {
  pointerId: number;
  fromId: string;
  startX: number;
  startY: number;
  moved: boolean;
  dropped?: boolean | undefined;
}

export interface EdgeConnectionOptions {
  dispatch: Dispatch<EditorAction>;
  getBoxes: () => Readonly<Record<string, Rect>>;
  toGraph: (clientX: number, clientY: number) => Point;
  readOnly?: boolean | undefined;
}

export interface EdgeConnectionApi {
  pending: PendingConnection | null;
  armedFromId: string | null;
  onOutputPointerDown: (event: ReactPointerEvent, nodeId: string) => void;
  onInputPointerUp: (event: ReactPointerEvent, nodeId: string) => void;
  startArmed: (nodeId: string, detail?: number) => void;
  completeArmed: (nodeId: string) => boolean;
  /** Drop the in-flight or armed connection without dispatching, e.g. on Escape. */
  cancel: () => void;
}

/**
 * Output-port drag to input-port drop, plus click/keyboard arming.
 * A press that moves becomes a drag and suppresses the trailing click so a
 * finished drag never arms a second connection; a press without travel keeps
 * the normal button click for click-output-then-target authoring.
 */
export function useEdgeConnection({
  dispatch,
  getBoxes,
  toGraph,
  readOnly = false,
}: EdgeConnectionOptions): EdgeConnectionApi {
  const [pending, setPending] = useState<PendingConnection | null>(null);
  const [armedFromId, setArmedFromId] = useState<string | null>(null);
  const pendingRef = useRef<PendingConnection | null>(null);
  const armedRef = useRef<string | null>(null);
  const gestureRef = useRef<ConnectionGesture | null>(null);
  const suppressClickRef = useRef(false);

  const updatePending = useCallback((next: PendingConnection | null) => {
    pendingRef.current = next;
    setPending(next);
  }, []);

  const updateArmed = useCallback((next: string | null) => {
    armedRef.current = next;
    setArmedFromId(next);
  }, []);

  // Any fresh press starts a new gesture; a drag's trailing click arrives
  // before the next pointerdown and is the only click that stays suppressed.
  useEffect(() => {
    const resetClickSuppression = () => {
      suppressClickRef.current = false;
    };
    window.addEventListener('pointerdown', resetClickSuppression, true);
    return () => {
      window.removeEventListener('pointerdown', resetClickSuppression, true);
    };
  }, []);

  const finishGesture = useCallback(
    (suppressClick: boolean) => {
      if (suppressClick) suppressClickRef.current = true;
      gestureRef.current = null;
      updatePending(null);
    },
    [updatePending],
  );

  const onOutputPointerDown = useCallback(
    (event: ReactPointerEvent, nodeId: string) => {
      event.stopPropagation();
      if (readOnly || event.button !== 0 || pendingRef.current) return;
      const position = getBoxes()[nodeId];
      if (!position) return;
      const from = portOut(position);
      const startX = event.clientX;
      const startY = event.clientY;
      suppressClickRef.current = false;
      updateArmed(null);
      gestureRef.current = {
        pointerId: event.pointerId,
        fromId: nodeId,
        startX,
        startY,
        moved: false,
      };
      updatePending({ pointerId: event.pointerId, fromId: nodeId, from, to: from });
    },
    [getBoxes, readOnly, updateArmed, updatePending],
  );

  const cancel = useCallback(() => {
    suppressClickRef.current = false;
    gestureRef.current = null;
    updatePending(null);
    updateArmed(null);
  }, [updateArmed, updatePending]);

  const startArmed = useCallback(
    (nodeId: string, detail?: number) => {
      if (readOnly) return;
      if (detail !== undefined && detail > 0 && suppressClickRef.current) {
        suppressClickRef.current = false;
        return;
      }
      gestureRef.current = null;
      updatePending(null);
      updateArmed(armedRef.current === nodeId ? null : nodeId);
    },
    [readOnly, updateArmed, updatePending],
  );

  const completeArmed = useCallback(
    (nodeId: string): boolean => {
      if (readOnly) return false;
      const from = armedRef.current;
      if (from === null) return false;
      updateArmed(null);
      if (from === nodeId) return true;
      dispatch({ type: 'connect', from, to: nodeId });
      return true;
    },
    [dispatch, readOnly, updateArmed],
  );

  const onInputPointerUp = useCallback(
    (event: ReactPointerEvent, nodeId: string) => {
      event.stopPropagation();
      if (readOnly) return;
      const connection = pendingRef.current;
      if (connection?.pointerId !== event.pointerId) return;
      if (gestureRef.current) gestureRef.current.dropped = true;
      finishGesture(true);
      if (connection.fromId === nodeId) return;
      dispatch({ type: 'connect', from: connection.fromId, to: nodeId });
    },
    [dispatch, finishGesture, readOnly],
  );

  const onDragMove = useCallback(
    (event: PointerEvent) => {
      const gesture = gestureRef.current;
      if (gesture && !gesture.moved) {
        const travel = Math.hypot(event.clientX - gesture.startX, event.clientY - gesture.startY);
        if (travel >= DRAG_THRESHOLD) gesture.moved = true;
      }
      const current = pendingRef.current;
      if (!current) return;
      const next = { ...current, to: toGraph(event.clientX, event.clientY) };
      pendingRef.current = next;
      setPending(next);
    },
    [toGraph],
  );

  const onDragEnd = useCallback(() => {
    const gesture = gestureRef.current;
    if (!gesture) return;
    finishGesture(gesture.moved || gesture.dropped === true);
  }, [finishGesture]);

  useWindowPointerDrag(pending?.pointerId ?? null, onDragMove, onDragEnd);

  return {
    pending,
    armedFromId,
    onOutputPointerDown,
    onInputPointerUp,
    startArmed,
    completeArmed,
    cancel,
  };
}

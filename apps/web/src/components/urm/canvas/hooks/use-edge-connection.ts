import {
  useCallback,
  useState,
  type Dispatch,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import { portOut } from '../model/edge-geometry';
import type { EditorAction } from '../model/editor-state';
import type { Point, Rect } from '../model/types';
import { useWindowPointerDrag } from './use-window-pointer-drag';

interface PendingConnection {
  pointerId: number;
  fromId: string;
  from: Point;
  to: Point;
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
  startArmed: (nodeId: string) => void;
  completeArmed: (nodeId: string) => boolean;
  /** Drop the in-flight or armed connection without dispatching, e.g. on Escape. */
  cancel: () => void;
}

/**
 * Output-port drag to input-port drop, plus keyboard/click-to-connect arming.
 * Releasing or completing over a valid target dispatches `connect`.
 */
export function useEdgeConnection({
  dispatch,
  getBoxes,
  toGraph,
  readOnly = false,
}: EdgeConnectionOptions): EdgeConnectionApi {
  const [pending, setPending] = useState<PendingConnection | null>(null);
  const [armedFromId, setArmedFromId] = useState<string | null>(null);

  const onOutputPointerDown = useCallback(
    (event: ReactPointerEvent, nodeId: string) => {
      event.stopPropagation();
      if (readOnly || event.button !== 0 || pending) return;
      const position = getBoxes()[nodeId];
      if (!position) return;
      const from = portOut(position);
      setArmedFromId(null);
      setPending({ pointerId: event.pointerId, fromId: nodeId, from, to: from });
    },
    [getBoxes, pending, readOnly],
  );

  const cancel = useCallback(() => {
    setPending(null);
    setArmedFromId(null);
  }, []);

  const startArmed = useCallback(
    (nodeId: string) => {
      if (readOnly) return;
      setPending(null);
      setArmedFromId((current) => (current === nodeId ? null : nodeId));
    },
    [readOnly],
  );

  const completeArmed = useCallback(
    (nodeId: string): boolean => {
      if (readOnly || armedFromId === null) return false;
      setArmedFromId(null);
      if (armedFromId === nodeId) return true;
      dispatch({ type: 'connect', from: armedFromId, to: nodeId });
      return true;
    },
    [armedFromId, dispatch, readOnly],
  );

  const onInputPointerUp = useCallback(
    (event: ReactPointerEvent, nodeId: string) => {
      event.stopPropagation();
      const connection = pending;
      if (connection?.pointerId !== event.pointerId) return;
      setPending(null);
      if (connection.fromId === nodeId) return;
      dispatch({ type: 'connect', from: connection.fromId, to: nodeId });
    },
    [dispatch, pending],
  );

  useWindowPointerDrag(
    pending?.pointerId ?? null,
    (event) => {
      setPending((current) =>
        current ? { ...current, to: toGraph(event.clientX, event.clientY) } : current,
      );
    },
    () => {
      setPending(null);
    },
  );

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

import {
  useCallback,
  useState,
  type Dispatch,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import { portOut } from '../model/edge-geometry';
import type { EditorAction } from '../model/editor-state';
import type { Point } from '../model/types';
import { useWindowPointerDrag } from './use-window-pointer-drag';

interface PendingConnection {
  pointerId: number;
  fromId: string;
  from: Point;
  to: Point;
}

export interface EdgeConnectionOptions {
  dispatch: Dispatch<EditorAction>;
  getPositions: () => Readonly<Record<string, Point>>;
  toGraph: (clientX: number, clientY: number) => Point;
  readOnly?: boolean | undefined;
}

export interface EdgeConnectionApi {
  pending: PendingConnection | null;
  onOutputPointerDown: (event: ReactPointerEvent, nodeId: string) => void;
  onInputPointerUp: (event: ReactPointerEvent, nodeId: string) => void;
  /** Drop the in-flight connection without dispatching, e.g. on Escape. */
  cancel: () => void;
}

/**
 * Output-port drag to input-port drop. While a connection is in flight the
 * layer follows the pointer; releasing over an input port dispatches `connect`.
 * Releasing anywhere else cancels. `readOnly` disables starting a connection.
 */
export function useEdgeConnection({
  dispatch,
  getPositions,
  toGraph,
  readOnly = false,
}: EdgeConnectionOptions): EdgeConnectionApi {
  const [pending, setPending] = useState<PendingConnection | null>(null);

  const onOutputPointerDown = useCallback(
    (event: ReactPointerEvent, nodeId: string) => {
      event.stopPropagation();
      if (readOnly || event.button !== 0 || pending) return;
      const position = getPositions()[nodeId];
      if (!position) return;
      const from = portOut(position);
      setPending({ pointerId: event.pointerId, fromId: nodeId, from, to: from });
    },
    [getPositions, pending, readOnly],
  );

  const cancel = useCallback(() => {
    setPending(null);
  }, []);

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

  return { pending, onOutputPointerDown, onInputPointerUp, cancel };
}

import {
  useCallback,
  useRef,
  useState,
  type Dispatch,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import { snapToGrid, type EditorAction } from '../model/editor-state';
import { selectNode, toggleNode } from '../model/selection';
import type { Point, Selection, Viewport } from '../model/types';
import { useWindowPointerDrag } from './use-window-pointer-drag';

/** Pointer travel (screen px) before a press becomes a drag. */
const DRAG_THRESHOLD = 3;

interface DragState {
  ids: string[];
  startClientX: number;
  startClientY: number;
  zoom: number;
  origin: Point;
  applied: Point;
  started: boolean;
}

export interface NodeDragOptions {
  dispatch: Dispatch<EditorAction>;
  viewport: Viewport;
  getSelection: () => Selection;
  getPositions: () => Readonly<Record<string, Point>>;
  readOnly?: boolean | undefined;
  onFocus?: ((id: string) => void) | undefined;
  onPress: (pressed: boolean) => void;
}

export interface NodeDragApi {
  onNodePointerDown: (event: ReactPointerEvent, id: string) => void;
  finish: () => void;
}

/**
 * Node press/drag gesture. A press selects (additively with a modifier); a move
 * past the threshold dispatches one coalesced `moveNodes` begin/update/end
 * gesture. Screen deltas are divided by zoom, snapped together with the origin
 * so an incremental update never drifts off the grid.
 */
export function useNodeDrag({
  dispatch,
  viewport,
  getSelection,
  getPositions,
  readOnly = false,
  onFocus,
  onPress,
}: NodeDragOptions): NodeDragApi {
  const [pointerId, setPointerId] = useState<number | null>(null);
  const dragRef = useRef<DragState | null>(null);
  const finish = useCallback(() => {
    const state = dragRef.current;
    if (state?.started) {
      dispatch({ type: 'moveNodes', ids: state.ids, dx: 0, dy: 0, phase: 'end' });
    }
    dragRef.current = null;
    setPointerId(null);
    onPress(false);
  }, [dispatch, onPress]);

  const onNodePointerDown = useCallback(
    (event: ReactPointerEvent, id: string) => {
      event.stopPropagation();
      if (event.button !== 0 || dragRef.current) return;
      if (readOnly) {
        // В режиме чтения клик по блоку выделяет его: настройки открываются,
        // а перемещение и соединение остаются недоступными.
        const current = getSelection();
        const additive = event.ctrlKey || event.metaKey || event.shiftKey;
        dispatch({
          type: 'setSelection',
          selection: additive ? toggleNode(current, id) : selectNode(current, id),
        });
        onFocus?.(id);
        return;
      }
      const positions = getPositions();
      const origin = positions[id];
      if (!origin) return;

      const selection = getSelection();
      const additive = event.ctrlKey || event.metaKey || event.shiftKey;
      let ids: string[];
      if (additive) {
        const next = toggleNode(selection, id);
        dispatch({ type: 'setSelection', selection: next });
        if (!next.nodeIds.includes(id)) return;
        ids = next.nodeIds;
      } else if (!selection.nodeIds.includes(id)) {
        dispatch({ type: 'setSelection', selection: selectNode(selection, id) });
        ids = [id];
      } else {
        ids = selection.nodeIds;
      }

      dragRef.current = {
        ids,
        startClientX: event.clientX,
        startClientY: event.clientY,
        zoom: viewport.zoom,
        origin,
        applied: { x: 0, y: 0 },
        started: false,
      };
      setPointerId(event.pointerId);
      onPress(true);
      onFocus?.(id);
    },
    [dispatch, getPositions, getSelection, onFocus, onPress, readOnly, viewport.zoom],
  );

  useWindowPointerDrag(
    pointerId,
    (event) => {
      const state = dragRef.current;
      if (!state) return;
      if (!state.started) {
        const travel = Math.hypot(
          event.clientX - state.startClientX,
          event.clientY - state.startClientY,
        );
        if (travel < DRAG_THRESHOLD) return;
        state.started = true;
        dispatch({ type: 'moveNodes', ids: state.ids, dx: 0, dy: 0, phase: 'begin' });
      }
      const rawX = (event.clientX - state.startClientX) / state.zoom;
      const rawY = (event.clientY - state.startClientY) / state.zoom;
      const targetX = snapToGrid(state.origin.x + rawX) - state.origin.x;
      const targetY = snapToGrid(state.origin.y + rawY) - state.origin.y;
      const dx = targetX - state.applied.x;
      const dy = targetY - state.applied.y;
      if (dx === 0 && dy === 0) return;
      state.applied = { x: targetX, y: targetY };
      dispatch({ type: 'moveNodes', ids: state.ids, dx, dy, phase: 'update' });
    },
    finish,
  );

  return { onNodePointerDown, finish };
}

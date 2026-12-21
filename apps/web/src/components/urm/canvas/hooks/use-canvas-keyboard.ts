import { useCallback, useState, type Dispatch } from 'react';
import type { EditorAction, EditorState } from '../model/editor-state';
import type { Point } from '../model/types';
import { ZOOM_STEP, type CanvasViewportApi } from './use-canvas-viewport';

export type ArrowDirection = 'ArrowLeft' | 'ArrowRight' | 'ArrowUp' | 'ArrowDown';

/** A wide fork may have only diagonal successors in the requested direction. */
export function findNodeInDirection(
  positions: Readonly<Record<string, Point>>,
  fromId: string,
  direction: ArrowDirection,
): string | null {
  const from = positions[fromId];
  if (!from) return null;
  let best: string | null = null;
  let bestScore = Number.POSITIVE_INFINITY;
  for (const [id, point] of Object.entries(positions)) {
    if (id === fromId) continue;
    const dx = point.x - from.x;
    const dy = point.y - from.y;
    let primary: number;
    let cross: number;
    if (direction === 'ArrowRight') {
      primary = dx;
      cross = dy;
    } else if (direction === 'ArrowLeft') {
      primary = -dx;
      cross = dy;
    } else if (direction === 'ArrowDown') {
      primary = dy;
      cross = dx;
    } else {
      primary = -dy;
      cross = dx;
    }
    if (primary <= 0) continue;
    const score = primary + Math.abs(cross) * 0.75;
    if (score < bestScore) {
      bestScore = score;
      best = id;
    }
  }
  return best;
}

export interface CanvasKeyboardOptions {
  state: EditorState;
  positions: Readonly<Record<string, Point>>;
  onFit: () => void;
  dispatch: Dispatch<EditorAction>;
  viewport: CanvasViewportApi;
  readOnly?: boolean | undefined;
  onOpenSearch?: (() => void) | undefined;
  onEscape?: (() => void) | undefined;
  onNavigateNode: (id: string) => void;
}

export interface CanvasKeyboardApi {
  focusedId: string | null;
  setFocusedId: (id: string | null) => void;
  onKeyDown: (event: KeyboardEvent) => void;
}

function isTextTarget(target: EventTarget | null): boolean {
  return target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement;
}

/** One keydown, the state it reads and the callbacks it may fire. */
interface KeyContext {
  event: KeyboardEvent;
  mod: boolean;
  dispatch: Dispatch<EditorAction>;
  state: EditorState;
  positions: Readonly<Record<string, Point>>;
  onFit: () => void;
  viewport: CanvasViewportApi;
  readOnly: boolean;
  focusedId: string | null;
  setFocusedId: (id: string | null) => void;
  onOpenSearch: (() => void) | undefined;
  onEscape: (() => void) | undefined;
  onNavigateNode: (id: string) => void;
}

/** A handler returns true once it has consumed the key. */
type KeyHandler = (context: KeyContext) => boolean;

function handleHistory(context: KeyContext): boolean {
  const key = context.event.key;
  if (!context.mod || (key !== 'z' && key !== 'Z')) return false;
  if (context.readOnly) return true;
  context.event.preventDefault();
  context.dispatch({ type: context.event.shiftKey ? 'redo' : 'undo' });
  return true;
}

function handleSelectAll(context: KeyContext): boolean {
  const key = context.event.key;
  if (!context.mod || (key !== 'a' && key !== 'A')) return false;
  context.event.preventDefault();
  context.dispatch({
    type: 'setSelection',
    selection: {
      nodeIds: context.state.doc.body.nodes.map((node) => node.id),
      edgeIndexes: [],
    },
  });
  return true;
}

function handleOpenSearch(context: KeyContext): boolean {
  const key = context.event.key;
  if (!context.mod || (key !== 'f' && key !== 'F')) return false;
  context.event.preventDefault();
  context.onOpenSearch?.();
  return true;
}

function handleDelete(context: KeyContext): boolean {
  const key = context.event.key;
  if (key !== 'Delete' && key !== 'Backspace') return false;
  if (context.readOnly) return true;
  context.event.preventDefault();
  context.dispatch({ type: 'deleteSelection' });
  return true;
}

function handleEscape(context: KeyContext): boolean {
  if (context.event.key !== 'Escape') return false;
  context.event.preventDefault();
  context.onEscape?.();
  return true;
}

function handleZoom(context: KeyContext): boolean {
  const key = context.event.key;
  if (key === '+' || key === '=') {
    context.event.preventDefault();
    context.viewport.zoomBy(ZOOM_STEP);
    return true;
  }
  if (key === '-') {
    context.event.preventDefault();
    context.viewport.zoomBy(1 / ZOOM_STEP);
    return true;
  }
  if (key === '0') {
    context.event.preventDefault();
    context.onFit();
    return true;
  }
  return false;
}

function isArrowKey(key: string): key is ArrowDirection {
  return key === 'ArrowLeft' || key === 'ArrowRight' || key === 'ArrowUp' || key === 'ArrowDown';
}

function handleArrows(context: KeyContext): boolean {
  const key = context.event.key;
  if (!isArrowKey(key)) return false;
  if (context.mod) return false;
  context.event.preventDefault();
  const current = context.focusedId ?? context.state.doc.body.start;
  const next = findNodeInDirection(context.positions, current, key);
  if (next) {
    context.setFocusedId(next);
    context.onNavigateNode(next);
  }
  return true;
}

const KEY_HANDLERS: readonly KeyHandler[] = [
  handleHistory,
  handleSelectAll,
  handleOpenSearch,
  handleDelete,
  handleEscape,
  handleZoom,
  handleArrows,
];

/**
 * Canvas keyboard contract: arrows rove focus by geometry, Ctrl+Z/Ctrl+Shift+Z
 * undo/redo, Ctrl+A select
 * all, Delete removes, Escape cancels, +/- zoom and 0 fits. Mutations are
 * skipped in read-only mode; navigation still works.
 */
export function useCanvasKeyboard({
  state,
  positions,
  onFit,
  dispatch,
  viewport,
  readOnly = false,
  onOpenSearch,
  onEscape,
  onNavigateNode,
}: CanvasKeyboardOptions): CanvasKeyboardApi {
  const [storedFocusedId, setStoredFocusedId] = useState<string | null>(null);
  const focusedId = storedFocusedId !== null && positions[storedFocusedId] ? storedFocusedId : null;

  const onKeyDown = useCallback(
    (event: KeyboardEvent) => {
      if (
        isTextTarget(event.target) ||
        (event.target instanceof Element && event.target.closest('[role="search"]'))
      )
        return;
      const context: KeyContext = {
        event,
        mod: event.ctrlKey || event.metaKey,
        dispatch,
        state,
        positions,
        onFit,
        viewport,
        readOnly,
        focusedId,
        setFocusedId: setStoredFocusedId,
        onOpenSearch,
        onEscape,
        onNavigateNode,
      };
      for (const handler of KEY_HANDLERS) {
        if (handler(context)) return;
      }
    },
    [
      dispatch,
      focusedId,
      onEscape,
      onFit,
      onNavigateNode,
      onOpenSearch,
      positions,
      readOnly,
      state,
      viewport,
    ],
  );

  return { focusedId, setFocusedId: setStoredFocusedId, onKeyDown };
}

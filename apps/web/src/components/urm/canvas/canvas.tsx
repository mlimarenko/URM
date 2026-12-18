import {
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type Dispatch,
  type DragEvent,
  type PointerEvent as ReactPointerEvent,
  type Ref,
} from 'react';
import type { ActionDefinition, Violation } from '@/api';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { cn } from '@/lib/utils';
import { parseBlockPayload } from './block-types';
import { indexViolations } from './model/diagnostics';
import type { PlaceBlock } from './model/body-layout';
import {
  canRedo,
  canUndo,
  connectRefusal,
  type EditorAction,
  type EditorState,
} from './model/editor-state';
import { toast } from 'sonner';
import { nodesInRect, selectEdge, selectNode } from './model/selection';
import {
  GRID,
  ROW_GAP,
  emptySelection,
  type Point,
  type ProcessEdge,
  type Rect,
  type Viewport,
} from './model/types';
import { CanvasNode, type RunStepStatus } from './canvas-node';
import { CanvasOverview } from './canvas-overview';
import { CanvasToolbar } from './canvas-toolbar';
import { EdgeLayer } from './edge-layer';
import { GraphSearch } from './graph-search';
import { useCanvasGeometry } from './hooks/use-canvas-geometry';
import {
  CULL_MARGIN,
  FALLBACK_HEIGHT,
  FALLBACK_WIDTH,
  ZOOM_STEP,
  useCanvasViewport,
} from './hooks/use-canvas-viewport';
import { useCanvasKeyboard } from './hooks/use-canvas-keyboard';
import { useEdgeConnection } from './hooks/use-edge-connection';
import { useNodeDrag } from './hooks/use-node-drag';
import { useWindowPointerDrag } from './hooks/use-window-pointer-drag';
import { useCanvasGesture } from './hooks/use-canvas-gesture';

/** Минимальная ширина панели холста, при которой карта показывается сразу. */
const MINIMAP_MIN_WIDTH = 640;

/** Порог масштаба, ниже которого с карточек убираются второстепенные бейджи. */
const COMPACT_ZOOM_THRESHOLD = 0.65;

/**
 * Port highlight for a node while a connection drag is pending: the source and
 * its existing targets are invalid, every other node is a valid target.
 */
function connectTarget(
  nodeId: string,
  pendingFrom: string | null,
  edges: readonly ProcessEdge[],
): 'valid' | 'invalid' | undefined {
  if (pendingFrom === null) return undefined;
  if (nodeId === pendingFrom) return 'invalid';
  if (edges.some((edge) => edge.from === pendingFrom && edge.to === nodeId)) return 'invalid';
  return 'valid';
}

export interface CanvasProps {
  placementRef?: Ref<PlaceBlock> | undefined;
  state: EditorState;
  catalog?: readonly ActionDefinition[] | undefined;
  dispatch: Dispatch<EditorAction>;
  violations?: readonly Violation[] | undefined;
  readOnly?: boolean | undefined;
  editingLocked?: boolean;
  statuses?: Readonly<Record<string, RunStepStatus>> | undefined;
  viewMode?: 'diagram' | 'list' | undefined;
  onToggleViewMode?: ((mode: 'diagram' | 'list') => void) | undefined;
  onValidate?: (() => void) | undefined;
  onSelectNode?: ((nodeId: string) => void) | undefined;
  onOpenPalette?: (() => void) | undefined;
  onSave?: (() => void) | undefined;
  initialViewport?: Viewport | undefined;
  className?: string | undefined;
}

/**
 * Visual process constructor canvas. Controlled by the parent: `state` and
 * `dispatch` own the document, the component owns only the viewport, marquee,
 * pan and search UI. Graph coordinates grow top to bottom; the plane holding the
 * SVG edge layer and the HTML node layer shares one transform.
 */
export function Canvas({
  placementRef,
  state,
  catalog,
  dispatch,
  violations,
  readOnly: declaredReadOnly = false,
  editingLocked = false,
  statuses,
  viewMode,
  onToggleViewMode,
  onValidate,
  onSelectNode,
  onOpenPalette,
  onSave,
  initialViewport,
  className,
}: Readonly<CanvasProps>) {
  const t = useText();
  const readOnly = declaredReadOnly || editingLocked;
  const viewportApi = useCanvasViewport(initialViewport);
  const {
    viewport,
    size,
    containerRef,
    toGraph,
    panBy,
    zoomAt,
    fitToContent,
    framing,
    centerOn,
    hold,
  } = viewportApi;
  // Selecting a block opens the inspector on pointerdown. Keep the world under
  // the pointer steady until the click or drag is complete.
  const [pressedWidth, setPressedWidth] = useState<number | null>(null);
  const { measure, boxes, positions, routes, bounds, placeBlock } = useCanvasGeometry(
    state.doc,
    pressedWidth ?? size.width,
  );
  const setPressed = useCallback(
    (pressed: boolean) => {
      setPressedWidth(pressed ? size.width : null);
    },
    [size.width],
  );
  const dispatchGesture = useCallback(
    (action: EditorAction) => {
      if (action.type === 'addNode' || (action.type === 'moveNodes' && action.phase === 'begin')) {
        hold();
        dispatch({ ...action, origin: positions });
      } else dispatch(action);
    },
    [dispatch, hold, positions],
  );

  const stateRef = useRef(state);
  useEffect(() => {
    stateRef.current = state;
  }, [state]);
  const getSelection = useCallback(() => stateRef.current.selection, []);
  const getPositions = useCallback(() => positions, [positions]);
  const getBoxes = useCallback(() => boxes, [boxes]);
  useImperativeHandle(placementRef, () => placeBlock, [placeBlock]);

  const [minimapOverride, setMinimapOverride] = useState<boolean | null>(null);
  const [overview, setOverview] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);

  // Карта по умолчанию скрыта на узкой панели холста, пока её не тронули.
  const autoMinimap =
    size.width >= MINIMAP_MIN_WIDTH &&
    bounds !== null &&
    (bounds.width * viewport.zoom > size.width || bounds.height * viewport.zoom > size.height);
  const minimap = minimapOverride ?? autoMinimap;

  const fit = useCallback(() => {
    setOverview(true);
    fitToContent(bounds);
  }, [bounds, fitToContent]);
  const selected = state.selection.nodeIds[0];
  const focus = boxes[selected ?? state.doc.body.start];
  const followId = typeof framing === 'object' ? framing.nodeId : null;
  const auto = framing === 'auto';
  useLayoutEffect(() => {
    if (pressedWidth !== null || !size.width || !size.height) return;
    if (auto) fitToContent(bounds, overview ? undefined : focus);
    // Search can open the inspector and reflow a whole branch after the
    // initial focus request. Follow its id, not its old screen coordinate.
    if (followId) {
      const box = boxes[followId];
      if (!box || (selected && selected !== followId)) hold();
      else centerOn({ x: box.x + box.width / 2, y: box.y + box.height / 2 }, followId);
    }
  }, [
    auto,
    bounds,
    boxes,
    centerOn,
    fitToContent,
    focus,
    followId,
    hold,
    overview,
    pressedWidth,
    selected,
    size,
  ]);
  const [marquee, setMarquee] = useState<Rect | null>(null);
  const [marqueePointerId, setMarqueePointerId] = useState<number | null>(null);
  const marqueeStart = useRef<Point | null>(null);
  const marqueeRect = useRef<Rect | null>(null);
  const spaceHeld = useRef(false);

  const connection = useEdgeConnection({ dispatch, getBoxes, toGraph, readOnly });

  const closeSearch = useCallback(() => {
    setSearchOpen(false);
  }, []);

  const centerOnNode = useCallback(
    (id: string) => {
      const box = boxes[id];
      if (!box) return;
      centerOn({ x: box.x + box.width / 2, y: box.y + box.height / 2 }, id);
    },
    [boxes, centerOn],
  );
  const [focusRequest, setFocusRequest] = useState<{ id: string } | null>(null);
  const requestNodeFocus = useCallback(
    (id: string) => {
      centerOnNode(id);
      setFocusRequest({ id });
    },
    [centerOnNode],
  );

  const keyboard = useCanvasKeyboard({
    state,
    positions,
    onFit: fit,
    dispatch: dispatchGesture,
    viewport: viewportApi,
    readOnly,
    onNavigateNode: requestNodeFocus,
    onOpenSearch: () => {
      setSearchOpen(true);
    },
    onEscape: () => {
      connection.cancel();
      setSearchOpen(false);
      dispatch({ type: 'setSelection', selection: emptySelection() });
    },
  });

  const drag = useNodeDrag({
    dispatch: dispatchGesture,
    onPress: setPressed,
    viewport,
    getSelection,
    getPositions,
    readOnly,
    onFocus: keyboard.setFocusedId,
  });
  const clearSelection = useCallback(() => {
    dispatch({ type: 'setSelection', selection: emptySelection() });
  }, [dispatch]);
  const camera = useCanvasGesture({
    panBy,
    zoomAt,
    onBlankClick: clearSelection,
    onPinchStart: () => {
      drag.finish();
      connection.cancel();
      marqueeStart.current = null;
      marqueeRect.current = null;
      setMarquee(null);
      setMarqueePointerId(null);
    },
  });

  // Native keydown listener: the container is a non-interactive
  // `role="application"` surface, so the handler must not sit in a JSX prop.
  // Focus enters through the node buttons (roving tabindex) or a background
  // click; both paths bubble keydown back to this element.
  const { onKeyDown } = keyboard;
  useEffect(() => {
    const element = containerRef.current;
    if (!element) return;
    element.addEventListener('keydown', onKeyDown);
    return () => {
      element.removeEventListener('keydown', onKeyDown);
    };
  }, [containerRef, onKeyDown]);

  useEffect(() => {
    const element = containerRef.current;
    if (keyboard.focusedId !== focusRequest?.id) return;
    // Search unmounts before this effect and can leave focus on body. Restore
    // an explicit navigation request, but never steal sheet or input focus.
    const active = document.activeElement;
    if (
      active?.closest('[role="dialog"], [role="alertdialog"]') ||
      active instanceof HTMLInputElement ||
      active instanceof HTMLTextAreaElement ||
      active instanceof HTMLSelectElement
    )
      return;
    element
      ?.querySelector<HTMLButtonElement>('button[data-node-id][tabindex="0"]')
      ?.focus({ preventScroll: true });
  }, [containerRef, focusRequest, keyboard.focusedId]);

  const violationIndex = useMemo(
    () => indexViolations(violations ?? [], state.doc.body),
    [violations, state.doc.body],
  );
  const { nodes, edges } = state.doc.body;
  const hasBoundaries = nodes.length > 1 || edges.some((edge) => edge.to !== null || edge.when);
  const sourcesWithArrows = useMemo(
    () => new Set(edges.filter((_, i) => routes[i]).map((edge) => edge.from)),
    [edges, routes],
  );

  const visibleNodes = useMemo(() => {
    const width = size.width > 0 ? size.width : FALLBACK_WIDTH;
    const height = size.height > 0 ? size.height : FALLBACK_HEIGHT;
    const left = -viewport.x / viewport.zoom - CULL_MARGIN;
    const top = -viewport.y / viewport.zoom - CULL_MARGIN;
    const right = (width - viewport.x) / viewport.zoom + CULL_MARGIN;
    const bottom = (height - viewport.y) / viewport.zoom + CULL_MARGIN;
    const selectedIds = new Set(state.selection.nodeIds);
    return state.doc.body.nodes.filter((node) => {
      if (selectedIds.has(node.id) || node.id === keyboard.focusedId) return true;
      const point = boxes[node.id];
      if (!point) return true;
      return (
        point.x <= right &&
        point.x + point.width >= left &&
        point.y <= bottom &&
        point.y + point.height >= top
      );
    });
  }, [
    boxes,
    keyboard.focusedId,
    size.height,
    size.width,
    state.doc,
    state.selection.nodeIds,
    viewport,
  ]);

  const handleActivateNode = useCallback(
    (id: string) => {
      if (!readOnly && connection.armedFromId !== null) {
        if (connection.completeArmed(id)) return;
      }
      dispatch({ type: 'setSelection', selection: selectNode(emptySelection(), id) });
      keyboard.setFocusedId(id);
      onSelectNode?.(id);
    },
    [connection, dispatch, keyboard, onSelectNode, readOnly],
  );
  const handleSelectSearchResult = useCallback(
    (id: string) => {
      dispatch({ type: 'setSelection', selection: selectNode(emptySelection(), id) });
      keyboard.setFocusedId(id);
      requestNodeFocus(id);
    },
    [dispatch, keyboard, requestNodeFocus],
  );

  const handleSelectEdge = useCallback(
    (index: number) => {
      containerRef.current?.focus({ preventScroll: true });
      dispatch({ type: 'setSelection', selection: selectEdge(emptySelection(), index) });
    },
    [containerRef, dispatch],
  );
  const handleSetWhen = useCallback(
    (index: number, when: string | undefined) => {
      dispatch({ type: 'setEdgeWhen', index, when });
    },
    [dispatch],
  );
  const handleDeleteNode = useCallback(
    (id: string) => {
      dispatch({ type: 'setSelection', selection: { nodeIds: [id], edgeIndexes: [] } });
      dispatch({ type: 'deleteSelection' });
    },
    [dispatch],
  );

  /* ── Marquee selection ── */
  useWindowPointerDrag(
    marqueePointerId,
    (event) => {
      const start = marqueeStart.current;
      if (!start) return;
      const box = containerRef.current?.getBoundingClientRect();
      const left = box ? box.left : 0;
      const top = box ? box.top : 0;
      const rect = {
        x: start.x - left,
        y: start.y - top,
        width: event.clientX - start.x,
        height: event.clientY - start.y,
      };
      marqueeRect.current = rect;
      setMarquee(rect);
    },
    () => {
      const rect = marqueeRect.current;
      marqueeStart.current = null;
      marqueeRect.current = null;
      setMarquee(null);
      setMarqueePointerId(null);
      if (!rect) return;
      if (Math.abs(rect.width) < 3 && Math.abs(rect.height) < 3) {
        dispatch({ type: 'setSelection', selection: emptySelection() });
        return;
      }
      const graphRect: Rect = {
        x: (rect.x - viewport.x) / viewport.zoom,
        y: (rect.y - viewport.y) / viewport.zoom,
        width: rect.width / viewport.zoom,
        height: rect.height / viewport.zoom,
      };
      const ids = nodesInRect(boxes, graphRect);
      dispatch({ type: 'setSelection', selection: { nodeIds: ids, edgeIndexes: [] } });
    },
  );

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent): void => {
      if (
        event.code === 'Space' &&
        !(event.target instanceof HTMLInputElement) &&
        !(event.target instanceof HTMLTextAreaElement)
      ) {
        spaceHeld.current = true;
      }
    };
    const onKeyUp = (event: KeyboardEvent): void => {
      if (event.code === 'Space') spaceHeld.current = false;
    };
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('keyup', onKeyUp);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('keyup', onKeyUp);
    };
  }, []);

  useEffect(() => {
    const element = containerRef.current;
    if (!element) return;
    const onWheel = (event: WheelEvent): void => {
      event.preventDefault();
      zoomAt(Math.exp(-event.deltaY * 0.0015), event.clientX, event.clientY);
    };
    element.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      element.removeEventListener('wheel', onWheel);
    };
  }, [containerRef, zoomAt]);

  const handleBackgroundPointerDown = (event: ReactPointerEvent<HTMLDivElement>): void => {
    if (event.button !== 0 && event.button !== 1) return;
    // Only a press that starts on the blank itself may pan or marquee; a node,
    // port or edge stops propagation before this handler.
    if (event.target !== event.currentTarget) return;
    if (event.button === 1 || spaceHeld.current) {
      event.preventDefault();
      camera.startPan(event);
      return;
    }
    // Blank left drag pans by default — the whole background behaves as a
    // hand. Shift+drag draws the selection marquee instead.
    if (event.shiftKey) {
      if (marqueeStart.current) return;
      marqueeStart.current = { x: event.clientX, y: event.clientY };
      setMarqueePointerId(event.pointerId);
      marqueeRect.current = { x: 0, y: 0, width: 0, height: 0 };
      setMarquee({ x: 0, y: 0, width: 0, height: 0 });
      return;
    }
    event.preventDefault();
    camera.startPan(event);
  };

  const handleDragOver = (event: DragEvent<HTMLDivElement>): void => {
    if (readOnly) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = 'copy';
  };

  const handleDrop = (event: DragEvent<HTMLDivElement>): void => {
    if (readOnly) return;
    event.preventDefault();
    const payload = parseBlockPayload(event.dataTransfer.getData('application/x-urm-block'));
    if (!payload) return;
    const at = toGraph(event.clientX, event.clientY);
    if (!Number.isFinite(at.x) || !Number.isFinite(at.y)) return;
    dispatchGesture({
      type: 'addNode',
      kind: payload.kind,
      ...(payload.action ? { action: payload.action } : {}),
      at,
    });
  };

  const handleDropOnNode = useCallback(
    (event: DragEvent<HTMLButtonElement>, nodeId: string): void => {
      if (readOnly) return;
      const payload = parseBlockPayload(event.dataTransfer.getData('application/x-urm-block'));
      if (!payload) return;
      event.preventDefault();
      event.stopPropagation();
      const box = boxes[nodeId];
      dispatchGesture({
        type: 'addNode',
        kind: payload.kind,
        ...(payload.action ? { action: payload.action } : {}),
        connectFrom: nodeId,
        ...(box ? { at: { x: box.x, y: box.y + box.height + ROW_GAP } } : {}),
      });
    },
    [boxes, dispatchGesture, readOnly],
  );

  const handleDropOnEdge = useCallback(
    (event: DragEvent<SVGPathElement>, edgeIndex: number): void => {
      if (readOnly) return;
      const payload = parseBlockPayload(event.dataTransfer.getData('application/x-urm-block'));
      if (!payload) return;
      event.preventDefault();
      event.stopPropagation();
      const at = toGraph(event.clientX, event.clientY);
      dispatchGesture({
        type: 'addNode',
        kind: payload.kind,
        ...(payload.action ? { action: payload.action } : {}),
        insertOnEdge: edgeIndex,
        ...(Number.isFinite(at.x) && Number.isFinite(at.y) ? { at } : {}),
      });
    },
    [dispatchGesture, readOnly, toGraph],
  );

  const activeNodeId =
    keyboard.focusedId ?? (state.doc.body.start !== '' ? state.doc.body.start : null);
  const pendingFrom = connection.pending?.fromId ?? connection.armedFromId;
  const focusedNodeSet = useMemo(() => {
    if (state.selection.nodeIds.length === 0 && state.selection.edgeIndexes.length === 0) {
      return null;
    }
    const related = new Set<string>(state.selection.nodeIds);
    for (const edgeIndex of state.selection.edgeIndexes) {
      const edge = edges[edgeIndex];
      if (!edge) continue;
      related.add(edge.from);
      if (edge.to !== null) related.add(edge.to);
    }
    for (const edge of edges) {
      if (state.selection.nodeIds.includes(edge.from) && edge.to !== null) related.add(edge.to);
      if (edge.to !== null && state.selection.nodeIds.includes(edge.to)) related.add(edge.from);
    }
    return related;
  }, [edges, state.selection.edgeIndexes, state.selection.nodeIds]);

  /** Отказ связи должен быть слышен: подсветка порта плюс текст причины. */
  const dropConnect = (event: ReactPointerEvent, nodeId: string) => {
    const from = connection.pending?.fromId;
    if (!from || connection.pending?.pointerId !== event.pointerId) return;
    const refusal = connectRefusal(state.doc.body, from, nodeId);
    if (refusal !== null) {
      connection.cancel();
      toast.error(refusal === 'duplicate' ? t('canvasConnectDuplicate') : t('canvasConnectSelf'));
      return;
    }
    connection.onInputPointerUp(event, nodeId);
  };

  const singleSelectedNodeId =
    !readOnly && state.selection.nodeIds.length === 1 && state.selection.edgeIndexes.length === 0
      ? state.selection.nodeIds[0]
      : undefined;
  const selectedNodeBox = singleSelectedNodeId ? boxes[singleSelectedNodeId] : undefined;

  const gridSize = GRID * 3 * viewport.zoom;
  const gridStyle: CSSProperties = {
    backgroundImage:
      readOnly || viewport.zoom < 0.7
        ? 'none'
        : 'radial-gradient(circle, var(--border) 1px, transparent 1px)',
    backgroundSize: `${String(gridSize)}px ${String(gridSize)}px`,
    backgroundPosition: `${String(viewport.x)}px ${String(viewport.y)}px`,
  };

  return (
    <div className={cn('flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden', className)}>
      <CanvasToolbar
        zoom={viewport.zoom}
        canUndo={canUndo(state)}
        canRedo={canRedo(state)}
        minimap={minimap}
        readOnly={declaredReadOnly}
        editingLocked={editingLocked}
        onZoomIn={() => {
          viewportApi.zoomBy(ZOOM_STEP);
        }}
        onZoomOut={() => {
          viewportApi.zoomBy(1 / ZOOM_STEP);
        }}
        onFit={fit}
        onAutoLayout={() => {
          dispatch({ type: 'autoLayout' });
          fit();
        }}
        onUndo={() => {
          dispatch({ type: 'undo' });
        }}
        onRedo={() => {
          dispatch({ type: 'redo' });
        }}
        onToggleMinimap={() => {
          setMinimapOverride((current) => !(current ?? autoMinimap));
        }}
        viewMode={viewMode}
        onToggleViewMode={onToggleViewMode}
        onValidate={onValidate}
        onOpenSearch={() => {
          setSearchOpen(true);
        }}
        onOpenPalette={onOpenPalette}
        onSave={onSave}
      />

      <div
        ref={containerRef}
        data-testid="canvas"
        role="application"
        aria-label={t('canvasAria')}
        tabIndex={-1}
        data-fitted={initialViewport || (size.width && size.height) ? 'true' : undefined}
        className={cn(
          'relative min-h-0 flex-1 touch-none overflow-hidden bg-muted/30 outline-none cursor-grab focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset',
          camera.active && 'cursor-grabbing',
        )}
        style={gridStyle}
        onPointerDownCapture={camera.onPointerDownCapture}
        onPointerDown={handleBackgroundPointerDown}
        onDragOver={handleDragOver}
        onDrop={handleDrop}
      >
        <div
          data-canvas-world
          className="absolute left-0 top-0 origin-top-left"
          style={{
            transform: `translate(${String(viewport.x)}px, ${String(viewport.y)}px) scale(${String(viewport.zoom)})`,
          }}
        >
          <EdgeLayer
            body={state.doc.body}
            routes={routes}
            selection={state.selection}
            pending={connection.pending}
            readOnly={readOnly}
            onSelectEdge={handleSelectEdge}
            onSetWhen={handleSetWhen}
            onDropBlockOnEdge={readOnly ? undefined : handleDropOnEdge}
          />
          {visibleNodes.map((node) => (
            <CanvasNode
              catalog={catalog}
              key={node.id}
              node={node}
              position={positions[node.id] ?? { x: 0, y: 0 }}
              measure={measure}
              isStart={hasBoundaries && node.id === state.doc.body.start}
              isFinish={hasBoundaries && !sourcesWithArrows.has(node.id)}
              selected={state.selection.nodeIds.includes(node.id)}
              dimmed={focusedNodeSet !== null && !focusedNodeSet.has(node.id)}
              compact={viewport.zoom < COMPACT_ZOOM_THRESHOLD}
              violations={violationIndex.byNode.get(node.id)}
              status={statuses?.[node.id]}
              readOnly={readOnly}
              connect={connectTarget(node.id, pendingFrom, state.doc.body.edges)}
              tabIndex={activeNodeId === node.id ? 0 : -1}
              onPointerDown={drag.onNodePointerDown}
              onActivate={handleActivateNode}
              onStartConnect={readOnly ? undefined : connection.onOutputPointerDown}
              onClickOutPort={readOnly ? undefined : connection.startArmed}
              onDropConnect={readOnly ? undefined : dropConnect}
              onClickInPort={
                readOnly || connection.armedFromId === null
                  ? undefined
                  : (targetId) => {
                      connection.completeArmed(targetId);
                    }
              }
              onDropBlock={readOnly ? undefined : handleDropOnNode}
              onDelete={readOnly ? undefined : handleDeleteNode}
            />
          ))}
          {singleSelectedNodeId && selectedNodeBox && connection.armedFromId === null ? (
            <div
              data-testid="canvas-node-quick-actions"
              className="pointer-events-auto absolute flex items-center gap-1 rounded-md border border-border bg-card/95 p-1 shadow-xs"
              style={{
                left: selectedNodeBox.x,
                top: selectedNodeBox.y + selectedNodeBox.height + 6,
              }}
              onPointerDown={(event) => {
                event.stopPropagation();
              }}
            >
              <Button
                type="button"
                variant="ghost"
                size="xs"
                onClick={() => {
                  if (onOpenPalette) {
                    onOpenPalette();
                  } else {
                    dispatchGesture({
                      type: 'addNode',
                      kind: 'action',
                      connectFrom: singleSelectedNodeId,
                      at: {
                        x: selectedNodeBox.x,
                        y: selectedNodeBox.y + selectedNodeBox.height + ROW_GAP,
                      },
                    });
                  }
                }}
              >
                {t('canvasAddAfter')}
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="xs"
                onClick={() => {
                  connection.startArmed(singleSelectedNodeId);
                }}
              >
                {t('canvasConnectFrom')}
              </Button>
            </div>
          ) : null}
        </div>
        {connection.armedFromId ? (
          <div
            role="status"
            className="pointer-events-auto absolute left-3 top-3 z-10 flex items-center gap-2 rounded-md border border-primary bg-card px-2.5 py-1.5 text-xs shadow-sm"
          >
            <span>{t('canvasConnectPickTarget', { from: connection.armedFromId })}</span>
            <Button type="button" variant="outline" size="xs" onClick={connection.cancel}>
              {t('canvasConnectCancel')}
            </Button>
          </div>
        ) : null}

        {marquee ? (
          <span
            data-testid="canvas-marquee"
            className="pointer-events-none absolute border border-primary bg-primary/10"
            style={{
              left: marquee.x,
              top: marquee.y,
              width: marquee.width,
              height: marquee.height,
            }}
          />
        ) : null}

        <GraphSearch
          catalog={catalog}
          nodes={state.doc.body.nodes}
          open={searchOpen}
          onSelect={handleSelectSearchResult}
          onClose={closeSearch}
        />

        {minimap ? (
          <CanvasOverview
            boxes={boxes}
            viewport={viewport}
            size={size}
            selection={state.selection}
            onCenter={centerOn}
          />
        ) : null}

        {!readOnly && state.doc.body.nodes.length === 0 ? (
          <div className="pointer-events-none absolute inset-x-0 bottom-10 flex justify-center px-6">
            <p className="max-w-xs text-center text-sm text-muted-foreground">
              {t('canvasEmptyHint')}
            </p>
          </div>
        ) : null}
      </div>
    </div>
  );
}

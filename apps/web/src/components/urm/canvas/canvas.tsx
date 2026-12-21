import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type Dispatch,
  type DragEvent,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import type { ActionDefinition, Violation } from '@/api';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { cn } from '@/lib/utils';
import { parseBlockPayload } from './block-types';
import { indexViolations } from './model/diagnostics';
import { useLanguage } from '@/i18n/context';
import { nodeDisplayLabel } from './model/node-label';
import { ArrowRight, CornerUpLeft, Circle, BookOpen } from 'lucide-react';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { BlockTypeIcon, blockTypeLabel } from './block-types';
import {
  canRedo,
  canUndo,
  connectRefusal,
  type EditorAction,
  type EditorState,
} from './model/editor-state';
import { toast } from 'sonner';
import { nodesInRect, selectEdge, selectNode, toggleNode } from './model/selection';
import {
  GRID,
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
  saveDisabled?: boolean | undefined;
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
  saveDisabled = false,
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
  const { language } = useLanguage();
  const { measure, boxes, positions, routes, bounds } = useCanvasGeometry(state.doc, size.width);
  const getBoxes = useCallback(() => boxes, [boxes]);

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
    if (!size.width || !size.height) return;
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
    dispatch,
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

  const clearSelection = useCallback(() => {
    connection.cancel();
    dispatch({ type: 'setSelection', selection: emptySelection() });
  }, [connection, dispatch]);
  const camera = useCanvasGesture({
    panBy,
    zoomAt,
    onBlankClick: clearSelection,
    onPinchStart: () => {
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

  const canConnect = useCallback(
    (from: string, to: string) => {
      const refusal = connectRefusal(state.doc.body, from, to);
      if (!refusal) return true;
      connection.cancel();
      toast.error(refusal === 'duplicate' ? t('canvasConnectDuplicate') : t('canvasConnectSelf'));
      return false;
    },
    [connection, state.doc.body, t],
  );
  const handleActivateNode = useCallback(
    (id: string) => {
      if (!readOnly && connection.armedFromId !== null) {
        if (canConnect(connection.armedFromId, id)) connection.completeArmed(id);
        return;
      }
      dispatch({ type: 'setSelection', selection: selectNode(emptySelection(), id) });
      keyboard.setFocusedId(id);
      onSelectNode?.(id);
    },
    [canConnect, connection, dispatch, keyboard, onSelectNode, readOnly],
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
    dispatch({
      type: 'addNode',
      kind: payload.kind,
      ...(payload.action ? { action: payload.action } : {}),
    });
  };

  const handleDropOnNode = useCallback(
    (event: DragEvent<HTMLButtonElement>, nodeId: string): void => {
      if (readOnly) return;
      const payload = parseBlockPayload(event.dataTransfer.getData('application/x-urm-block'));
      if (!payload) return;
      event.preventDefault();
      event.stopPropagation();
      dispatch({
        type: 'addNode',
        kind: payload.kind,
        ...(payload.action ? { action: payload.action } : {}),
        connectFrom: nodeId,
      });
    },
    [dispatch, readOnly],
  );

  const handleDropOnEdge = useCallback(
    (event: DragEvent<SVGPathElement>, edgeIndex: number): void => {
      if (readOnly) return;
      const payload = parseBlockPayload(event.dataTransfer.getData('application/x-urm-block'));
      if (!payload) return;
      event.preventDefault();
      event.stopPropagation();
      dispatch({
        type: 'addNode',
        kind: payload.kind,
        ...(payload.action ? { action: payload.action } : {}),
        insertOnEdge: edgeIndex,
      });
    },
    [dispatch, readOnly],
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
    if (canConnect(from, nodeId)) connection.onInputPointerUp(event, nodeId);
  };

  const singleSelectedNodeId =
    !readOnly && state.selection.nodeIds.length === 1 && state.selection.edgeIndexes.length === 0
      ? state.selection.nodeIds[0]
      : undefined;
  const armedNode = state.doc.body.nodes.find((node) => node.id === connection.armedFromId);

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
        saveDisabled={saveDisabled}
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
            zoom={viewport.zoom}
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
              onPointerDown={(event, id) => {
                event.stopPropagation();
                if (event.button !== 0 || connection.armedFromId !== null || connection.pending)
                  return;
                const select =
                  event.ctrlKey || event.metaKey || event.shiftKey ? toggleNode : selectNode;
                dispatch({ type: 'setSelection', selection: select(state.selection, id) });
                keyboard.setFocusedId(id);
              }}
              onActivate={handleActivateNode}
              onStartConnect={readOnly ? undefined : connection.onOutputPointerDown}
              onClickOutPort={readOnly ? undefined : connection.startArmed}
              onDropConnect={readOnly ? undefined : dropConnect}
              onClickInPort={
                readOnly || connection.armedFromId === null ? undefined : handleActivateNode
              }
              onDropBlock={readOnly ? undefined : handleDropOnNode}
              onDelete={readOnly ? undefined : handleDeleteNode}
            />
          ))}
        </div>
        {armedNode ? (
          <div
            role="status"
            className="pointer-events-auto absolute inset-x-3 top-3 z-10 max-w-fit flex items-center gap-2 rounded-md border border-primary bg-card px-2.5 py-1.5 text-xs shadow-sm"
          >
            <span className="min-w-0 wrap-anywhere">
              {t('canvasConnectPickTarget', {
                from: nodeDisplayLabel(armedNode, language, catalog),
              })}
            </span>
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
      {state.doc.body.nodes.length > 0 && (
        <div
          className="flex shrink-0 flex-wrap items-center gap-x-4 gap-y-1 border-t border-border bg-card px-3 py-1.5 text-xs text-muted-foreground"
          role="group"
          aria-label={t('canvasLegend')}
        >
          <Popover>
            <PopoverTrigger asChild>
              <Button variant="ghost" size="sm" type="button">
                <BookOpen aria-hidden="true" className="size-4" />
                {t('canvasLegend')}
              </Button>
            </PopoverTrigger>
            <PopoverContent align="start" side="top" aria-label={t('canvasLegend')}>
              <ul className="grid gap-2 text-sm">
                {[...new Set(state.doc.body.nodes.map((node) => node.type))].map((type) => (
                  <li className="flex items-center gap-2" key={type}>
                    <BlockTypeIcon type={type} className="size-4" />
                    {blockTypeLabel(type, language)}
                  </li>
                ))}
              </ul>
              <p className="mt-3 border-t pt-3 text-sm">{t('canvasLegendHelp')}</p>
            </PopoverContent>
          </Popover>
          <span className="inline-flex items-center gap-1">
            <ArrowRight aria-hidden="true" className="size-4" />
            {t('canvasTransition')}
          </span>
          {routes.some((route) => route && (route.isBackEdge || route.isSelfLoop)) && (
            <span className="inline-flex items-center gap-1">
              <CornerUpLeft aria-hidden="true" className="size-4" strokeDasharray="4 2" />
              {t('canvasReturn')}
            </span>
          )}
          {!readOnly && (
            <span className="hidden items-center gap-1 lg:inline-flex">
              <Circle aria-hidden="true" className="size-3 fill-primary text-primary" />
              {t('canvasPortHint')}
            </span>
          )}
          {singleSelectedNodeId && !connection.armedFromId && (
            <div
              data-testid="canvas-node-quick-actions"
              className="ml-auto flex flex-wrap items-center gap-1"
            >
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => {
                  if (onOpenPalette) onOpenPalette();
                  else
                    dispatch({
                      type: 'addNode',
                      kind: 'action',
                      connectFrom: singleSelectedNodeId,
                    });
                }}
              >
                {t('canvasAddAfter')}
              </Button>
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => {
                  connection.startArmed(singleSelectedNodeId);
                }}
              >
                {t('canvasConnectFrom')}
              </Button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

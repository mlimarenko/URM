import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type Dispatch,
  type DragEvent,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import type { ActionDefinition, Violation } from '@/api';
import { useText } from '@/i18n/messages';
import { cn } from '@/lib/utils';
import { indexViolations } from './model/diagnostics';
import {
  canRedo,
  canUndo,
  connectRefusal,
  type EditorAction,
  type EditorState,
} from './model/editor-state';
import { toast } from 'sonner';
import { selectEdge, selectNode } from './model/selection';
import {
  GRID,
  NODE_HEIGHT,
  NODE_WIDTH,
  emptySelection,
  type Point,
  type ProcessEdge,
  type ProcessNodeType,
  type Rect,
  type Viewport,
} from './model/types';
import { CanvasNode, type RunStepStatus } from './canvas-node';
import { CanvasOverview } from './canvas-overview';
import { CanvasToolbar } from './canvas-toolbar';
import { EdgeLayer } from './edge-layer';
import { GraphSearch } from './graph-search';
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

const DEFAULT_VIEWPORT: Viewport = { x: 0, y: 0, zoom: 1 };

/** Минимальная ширина панели холста, при которой карта показывается сразу. */
const MINIMAP_MIN_WIDTH = 640;

const NODE_TYPES = new Set<ProcessNodeType>([
  'action',
  'condition',
  'wait',
  'set',
  'subflow',
  'approval',
  'form',
]);

/** Palette drag payload (`application/x-urm-block`): `{ kind }` or `{ kind, action }`. */
function parseBlockKind(raw: string): ProcessNodeType | null {
  if (raw === '') return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed !== null && typeof parsed === 'object' && 'kind' in parsed) {
      const value = (parsed as { kind?: unknown }).kind;
      if (typeof value === 'string' && NODE_TYPES.has(value as ProcessNodeType)) {
        return value as ProcessNodeType;
      }
    }
  } catch {
    // Not JSON — nothing to drop.
  }
  return null;
}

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
  onOpenPalette?: (() => void) | undefined;
  onSave?: (() => void) | undefined;
  initialViewport?: Viewport | undefined;
  className?: string | undefined;
}

/**
 * Visual process constructor canvas. Controlled by the parent: `state` and
 * `dispatch` own the document, the component owns only the viewport, marquee,
 * pan and search UI. Graph coordinates grow left→right; the plane holding the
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
  onOpenPalette,
  onSave,
  initialViewport,
  className,
}: Readonly<CanvasProps>) {
  const t = useText();
  const readOnly = declaredReadOnly || editingLocked;
  const viewportApi = useCanvasViewport(initialViewport ?? DEFAULT_VIEWPORT);
  const { viewport, size, containerRef, toGraph, panBy, zoomAt, fitToContent } = viewportApi;

  const stateRef = useRef(state);
  useEffect(() => {
    stateRef.current = state;
  }, [state]);
  const getSelection = useCallback(() => stateRef.current.selection, []);
  const getPositions = useCallback(() => stateRef.current.doc.positions, []);

  const [minimapOverride, setMinimapOverride] = useState<boolean | null>(null);
  const [layoutNonce, setLayoutNonce] = useState(0);
  const [searchOpen, setSearchOpen] = useState(false);

  // Карта по умолчанию скрыта на узкой панели холста, пока её не тронули.
  const autoMinimap = size.width === 0 || size.width >= MINIMAP_MIN_WIDTH;
  const minimap = minimapOverride ?? autoMinimap;

  // Опубликованный граф сразу виден целиком; широкий редактор начинает со старта.
  // Изменение ширины панели не сдвигает уже открытый кадр из-под курсора.
  const fitted = useRef(initialViewport !== undefined);
  useEffect(() => {
    if (initialViewport !== undefined || fitted.current) return;
    if (size.width === 0 || size.height === 0) return;
    fitted.current = true;
    fitToContent(
      state.doc.positions,
      !readOnly && size.width >= 520 ? state.doc.body.start : undefined,
    );
    // Атрибут для e2e и отладки: кадр вписан, блоки больше не сдвинутся сами.
    containerRef.current?.setAttribute('data-fitted', 'true');
  }, [
    containerRef,
    fitToContent,
    initialViewport,
    readOnly,
    size.height,
    size.width,
    state.doc.positions,
    state.doc.body.start,
  ]);

  // Упорядочивание меняет позиции — возвращаем кадр к содержимому.
  /** Пользователь сам трогал кадр — авто-вписка больше не вмешивается. */
  const interacted = useRef(false);
  const lastLayoutNonce = useRef(0);
  useEffect(() => {
    if (layoutNonce === 0 || layoutNonce === lastLayoutNonce.current) return;
    lastLayoutNonce.current = layoutNonce;
    fitToContent(state.doc.positions);
  }, [fitToContent, layoutNonce, state.doc.positions]);
  const [marquee, setMarquee] = useState<Rect | null>(null);
  const [marqueePointerId, setMarqueePointerId] = useState<number | null>(null);
  const marqueeStart = useRef<Point | null>(null);
  const marqueeRect = useRef<Rect | null>(null);
  const spaceHeld = useRef(false);

  const connection = useEdgeConnection({ dispatch, getPositions, toGraph, readOnly });

  const closeSearch = useCallback(() => {
    setSearchOpen(false);
  }, []);

  const centerOnNode = useCallback(
    (id: string) => {
      const point = stateRef.current.doc.positions[id];
      if (!point) return;
      viewportApi.centerOn({ x: point.x + NODE_WIDTH / 2, y: point.y + NODE_HEIGHT / 2 });
    },
    [viewportApi],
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

  const drag = useNodeDrag({
    dispatch,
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
      ?.querySelector<HTMLButtonElement>('button[tabindex="0"]')
      ?.focus({ preventScroll: true });
  }, [containerRef, focusRequest, keyboard.focusedId]);

  const violationIndex = useMemo(
    () => indexViolations(violations ?? [], state.doc.body),
    [violations, state.doc.body],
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
      const point = state.doc.positions[node.id];
      if (!point) return true;
      return (
        point.x <= right &&
        point.x + NODE_WIDTH >= left &&
        point.y <= bottom &&
        point.y + NODE_HEIGHT >= top
      );
    });
  }, [keyboard.focusedId, size.height, size.width, state.doc, state.selection.nodeIds, viewport]);

  const handleActivateNode = useCallback(
    (id: string) => {
      dispatch({ type: 'setSelection', selection: selectNode(emptySelection(), id) });
      keyboard.setFocusedId(id);
    },
    [dispatch, keyboard],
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
      dispatch({ type: 'setSelection', selection: selectEdge(emptySelection(), index) });
    },
    [dispatch],
  );
  const handleSetWhen = useCallback(
    (index: number, when: string | undefined) => {
      dispatch({ type: 'setEdgeWhen', index, when });
    },
    [dispatch],
  );
  const handleDeleteEdge = useCallback(
    (index: number) => {
      dispatch({ type: 'disconnect', index });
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
      const ids = Object.entries(stateRef.current.doc.positions)
        .filter(([, point]) => {
          const left = Math.min(graphRect.x, graphRect.x + graphRect.width);
          const right = Math.max(graphRect.x, graphRect.x + graphRect.width);
          const top = Math.min(graphRect.y, graphRect.y + graphRect.height);
          const bottom = Math.max(graphRect.y, graphRect.y + graphRect.height);
          return (
            point.x <= right &&
            point.x + NODE_WIDTH >= left &&
            point.y <= bottom &&
            point.y + NODE_HEIGHT >= top
          );
        })
        .map(([id]) => id);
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
      interacted.current = true;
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
    const kind = parseBlockKind(event.dataTransfer.getData('application/x-urm-block'));
    if (!kind) return;
    const at = toGraph(event.clientX, event.clientY);
    if (!Number.isFinite(at.x) || !Number.isFinite(at.y)) return;
    dispatch({ type: 'addNode', kind, at });
  };

  const activeNodeId =
    keyboard.focusedId ?? (state.doc.body.start !== '' ? state.doc.body.start : null);
  const pendingFrom = connection.pending?.fromId ?? null;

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

  const gridSize = GRID * viewport.zoom;
  const gridStyle: CSSProperties = {
    backgroundImage: 'radial-gradient(circle, var(--border) 1px, transparent 1px)',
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
        onFit={() => {
          viewportApi.fitToContent(state.doc.positions);
        }}
        onAutoLayout={() => {
          dispatch({ type: 'autoLayout' });
          setLayoutNonce((current) => current + 1);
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
        data-fitted={initialViewport !== undefined ? 'true' : undefined}
        className={cn(
          'relative min-h-0 flex-1 touch-none overflow-hidden bg-muted/30 outline-none cursor-grab focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset',
          camera.active && 'cursor-grabbing',
        )}
        style={gridStyle}
        onPointerDownCapture={(event) => {
          interacted.current = true;
          camera.onPointerDownCapture(event);
        }}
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
            positions={state.doc.positions}
            selection={state.selection}
            pending={connection.pending}
            readOnly={readOnly}
            onSelectEdge={handleSelectEdge}
            onSetWhen={handleSetWhen}
            onDeleteEdge={handleDeleteEdge}
          />
          {visibleNodes.map((node) => {
            const isMultiNode =
              state.doc.body.nodes.length > 1 ||
              state.doc.body.edges.some((edge) => edge.to !== null || Boolean(edge.when));
            const outgoing = state.doc.body.edges.filter((e) => e.from === node.id);
            const isTerminal = outgoing.every((edge) => edge.to === null);

            return (
              <CanvasNode
                catalog={catalog}
                key={node.id}
                node={node}
                position={state.doc.positions[node.id] ?? { x: 0, y: 0 }}
                isStart={isMultiNode && node.id === state.doc.body.start}
                isFinish={isMultiNode && isTerminal}
                selected={state.selection.nodeIds.includes(node.id)}
                violations={violationIndex.byNode.get(node.id)}
                status={statuses?.[node.id]}
                readOnly={readOnly}
                connect={connectTarget(node.id, pendingFrom, state.doc.body.edges)}
                tabIndex={activeNodeId === node.id ? 0 : -1}
                onPointerDown={drag.onNodePointerDown}
                onActivate={handleActivateNode}
                onStartConnect={readOnly ? undefined : connection.onOutputPointerDown}
                onDropConnect={readOnly ? undefined : dropConnect}
                onDelete={readOnly ? undefined : handleDeleteNode}
              />
            );
          })}
        </div>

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
            positions={state.doc.positions}
            viewport={viewport}
            size={size}
            selection={state.selection}
            onCenter={viewportApi.centerOn}
          />
        ) : null}

        {!readOnly && state.doc.body.nodes.length <= 2 ? (
          <div className="pointer-events-none absolute inset-x-0 bottom-10 flex justify-center px-6">
            <p className="max-w-xs text-center text-sm text-muted-foreground/70">
              {t('canvasEmptyHint')}
            </p>
          </div>
        ) : null}
      </div>
    </div>
  );
}

import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';
import type { Point, Rect, Viewport } from '../model/types';
import type { EdgeGeometry } from '../model/edge-geometry';

/** Canvas zoom window and fit/pan constants. */
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 2;
export const ZOOM_STEP = 1.25;
export const FIT_PADDING = 24;
const FIT_MAX_ZOOM = 1;
export const MIN_READABLE_ZOOM = 0.82;
/** Screen size used until a `ResizeObserver` reports the real container box. */
export const FALLBACK_WIDTH = 800;
export const FALLBACK_HEIGHT = 600;
/** Extra graph-space margin so nodes just outside the viewport stay mounted. */
export { NODE_WIDTH as CULL_MARGIN } from '../model/types';

export interface CanvasSize {
  width: number;
  height: number;
}

function clampZoom(zoom: number): number {
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom));
}

/** Include detours and labels, not just the cards at the ends of the arrows. */
export function contentBounds(
  boxes: Readonly<Record<string, Rect>>,
  routes: readonly (EdgeGeometry | null)[] = [],
): Rect | null {
  const cards = Object.values(boxes);
  const first = cards[0];
  if (!first) return null;
  let minX = first.x;
  let minY = first.y;
  let maxX = first.x;
  let maxY = first.y;
  const include = ({ x, y, width = 0, height = 0 }: Point & Partial<Rect>) => {
    minX = Math.min(minX, x);
    minY = Math.min(minY, y);
    maxX = Math.max(maxX, x + width);
    maxY = Math.max(maxY, y + height);
  };
  for (const card of cards) include(card);
  for (const route of routes) {
    if (!route) continue;
    for (const point of route.points) include(point);
    if (route.labelBounds) include(route.labelBounds);
  }
  return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
}

export interface CanvasViewportApi {
  viewport: Viewport;
  /** Live container size; may be `{0,0}` until the observer fires. */
  size: CanvasSize;
  containerRef: RefObject<HTMLDivElement | null>;
  /** Screen (client) coordinates → graph coordinates. */
  toGraph: (clientX: number, clientY: number) => Point;
  /** Zoom by `factor` keeping the graph point under the cursor fixed. */
  zoomAt: (factor: number, clientX: number, clientY: number) => void;
  /** Zoom around the container centre. */
  zoomBy: (factor: number) => void;
  panBy: (dx: number, dy: number) => void;
  /** Fit all nodes; an initial focus keeps long graphs readable around their start. */
  fitToContent: (bounds: Rect | null, initialFocus?: Rect) => void;
  framing: 'auto' | 'manual' | { nodeId: string };
  hold: () => void;
  /** Put a graph point at the centre of the viewport. */
  centerOn: (point: Point, nodeId?: string) => void;
}

export function useCanvasViewport(initial?: Viewport): CanvasViewportApi {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [viewport, setViewport] = useState<Viewport>(() => ({
    x: initial?.x ?? 0,
    y: initial?.y ?? 0,
    zoom: clampZoom(initial?.zoom ?? 1),
  }));
  const [framing, setFraming] = useState<CanvasViewportApi['framing']>(initial ? 'manual' : 'auto');
  const hold = useCallback(() => {
    setFraming('manual');
  }, []);
  const [size, setSize] = useState<CanvasSize>({ width: 0, height: 0 });
  const sizeRef = useRef<CanvasSize>(size);

  useEffect(() => {
    const element = containerRef.current;
    if (!element || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver((entries) => {
      const box = entries[0]?.contentRect;
      const next = {
        width: box ? box.width : element.clientWidth,
        height: box ? box.height : element.clientHeight,
      };
      sizeRef.current = next;
      setSize(next);
    });
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, []);

  const effectiveSize = useCallback((): CanvasSize => {
    const current = sizeRef.current;
    return {
      width: current.width > 0 ? current.width : FALLBACK_WIDTH,
      height: current.height > 0 ? current.height : FALLBACK_HEIGHT,
    };
  }, []);

  const toGraph = useCallback(
    (clientX: number, clientY: number): Point => {
      const rect = containerRef.current?.getBoundingClientRect();
      const left = rect ? rect.left : 0;
      const top = rect ? rect.top : 0;
      const current = viewport;
      return {
        x: (clientX - left - current.x) / current.zoom,
        y: (clientY - top - current.y) / current.zoom,
      };
    },
    [viewport],
  );

  const zoomAt = useCallback((factor: number, clientX: number, clientY: number) => {
    setFraming('manual');
    const rect = containerRef.current?.getBoundingClientRect();
    const left = rect ? rect.left : 0;
    const top = rect ? rect.top : 0;
    setViewport((current) => {
      const zoom = Math.min(
        MAX_ZOOM,
        Math.max(Math.min(MIN_ZOOM, current.zoom), current.zoom * factor),
      );
      const graphX = (clientX - left - current.x) / current.zoom;
      const graphY = (clientY - top - current.y) / current.zoom;
      return { zoom, x: clientX - left - graphX * zoom, y: clientY - top - graphY * zoom };
    });
  }, []);

  const zoomBy = useCallback(
    (factor: number) => {
      const box = effectiveSize();
      // The centre is a point in the container's own coordinate system, and
      // `zoomAt` expects client coordinates: add the box origin back.
      const rect = containerRef.current?.getBoundingClientRect();
      zoomAt(
        factor,
        (rect ? rect.left : 0) + box.width / 2,
        (rect ? rect.top : 0) + box.height / 2,
      );
    },
    [effectiveSize, zoomAt],
  );

  const panBy = useCallback((dx: number, dy: number) => {
    setFraming('manual');
    setViewport((current) => ({ ...current, x: current.x + dx, y: current.y + dy }));
  }, []);

  const fitToContent = useCallback(
    (box: Rect | null, focus?: Rect) => {
      if (!box) return;
      const view = effectiveSize();
      const fit = Math.min(
        Math.max(1, view.width - FIT_PADDING * 2) / Math.max(box.width, 1),
        Math.max(1, view.height - FIT_PADDING * 2) / Math.max(box.height, 1),
        FIT_MAX_ZOOM,
      );
      const zoom = focus && fit < 0.6 ? MIN_READABLE_ZOOM : fit;
      const x =
        focus && box.width * zoom > view.width - FIT_PADDING * 2
          ? view.width / 2 - (focus.x + focus.width / 2) * zoom
          : view.width / 2 - (box.x + box.width / 2) * zoom;
      const y =
        focus && box.height * zoom > view.height - FIT_PADDING * 2
          ? Math.max(
              view.height - FIT_PADDING - (box.y + box.height) * zoom,
              Math.min(
                FIT_PADDING - box.y * zoom,
                view.height / 2 - (focus.y + focus.height / 2) * zoom,
              ),
            )
          : view.height / 2 - (box.y + box.height / 2) * zoom;
      setFraming('auto');
      setViewport({ x, y, zoom });
    },
    [effectiveSize],
  );

  const centerOn = useCallback(
    (point: Point, nodeId?: string) => {
      setFraming(nodeId ? { nodeId } : 'manual');
      const box = effectiveSize();
      setViewport((current) => {
        const zoom = nodeId ? Math.max(current.zoom, MIN_READABLE_ZOOM) : current.zoom;
        return { zoom, x: box.width / 2 - point.x * zoom, y: box.height / 2 - point.y * zoom };
      });
    },
    [effectiveSize],
  );

  return {
    viewport,
    size,
    containerRef,
    toGraph,
    zoomAt,
    zoomBy,
    panBy,
    fitToContent,
    centerOn,
    framing,
    hold,
  };
}

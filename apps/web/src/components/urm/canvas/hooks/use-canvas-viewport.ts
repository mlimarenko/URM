import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';
import { NODE_HEIGHT, NODE_WIDTH, type Point, type Rect, type Viewport } from '../model/types';

/** Canvas zoom window and fit/pan constants. */
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 2;
export const ZOOM_STEP = 1.25;
const FIT_PADDING = 48;
const FIT_MAX_ZOOM = 1;
const READABLE_ZOOM = 1;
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

/** Bounding box of every node rectangle, or `null` for an empty document. */
export function contentBounds(positions: Readonly<Record<string, Point>>): Rect | null {
  const points = Object.values(positions);
  const first = points[0];
  if (!first) return null;
  let minX = first.x;
  let minY = first.y;
  let maxX = first.x + NODE_WIDTH;
  let maxY = first.y + NODE_HEIGHT;
  for (const point of points) {
    minX = Math.min(minX, point.x);
    minY = Math.min(minY, point.y);
    maxX = Math.max(maxX, point.x + NODE_WIDTH);
    maxY = Math.max(maxY, point.y + NODE_HEIGHT);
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
  fitToContent: (positions: Readonly<Record<string, Point>>, initialFocus?: string) => void;
  /** Put a graph point at the centre of the viewport. */
  centerOn: (point: Point) => void;
}

export function useCanvasViewport(initial: Viewport): CanvasViewportApi {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [viewport, setViewport] = useState<Viewport>(() => ({
    x: initial.x,
    y: initial.y,
    zoom: clampZoom(initial.zoom),
  }));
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
    const rect = containerRef.current?.getBoundingClientRect();
    const left = rect ? rect.left : 0;
    const top = rect ? rect.top : 0;
    setViewport((current) => {
      const zoom = clampZoom(current.zoom * factor);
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
    setViewport((current) => ({ ...current, x: current.x + dx, y: current.y + dy }));
  }, []);

  const fitToContent = useCallback(
    (positions: Readonly<Record<string, Point>>, initialFocus?: string) => {
      const box = contentBounds(positions);
      if (!box) return;
      const view = effectiveSize();
      const zoom = clampZoom(
        Math.min(
          (view.width - FIT_PADDING * 2) / Math.max(box.width, 1),
          (view.height - FIT_PADDING * 2) / Math.max(box.height, 1),
          FIT_MAX_ZOOM,
        ),
      );
      const x = view.width / 2 - (box.x + box.width / 2) * zoom;
      const y = view.height / 2 - (box.y + box.height / 2) * zoom;
      const focus = initialFocus === undefined ? undefined : positions[initialFocus];
      setViewport(
        focus && zoom < READABLE_ZOOM
          ? {
              zoom: READABLE_ZOOM,
              x: FIT_PADDING - focus.x * READABLE_ZOOM,
              y: FIT_PADDING - focus.y * READABLE_ZOOM,
            }
          : { x, y, zoom },
      );
    },
    [effectiveSize],
  );

  const centerOn = useCallback(
    (point: Point) => {
      const box = effectiveSize();
      setViewport((current) => ({
        ...current,
        x: box.width / 2 - point.x * current.zoom,
        y: box.height / 2 - point.y * current.zoom,
      }));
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
  };
}

import { useCallback, useMemo, useState } from 'react';
import { displayPositions, nextBlockPlacement, type PlaceBlock } from '../model/body-layout';
import { routeEdges } from '../model/edge-geometry';
import { NODE_HEIGHT, NODE_WIDTH, type CanvasDoc, type Rect } from '../model/types';
import { contentBounds, FIT_PADDING, MIN_READABLE_ZOOM } from './use-canvas-viewport';

/** Measure before the world transform: changing zoom must never change the graph. */
export function useCanvasGeometry(doc: CanvasDoc, width: number) {
  const [heights, setHeights] = useState<ReadonlyMap<string, number>>(new Map());
  const [observer] = useState(() => {
    if (typeof ResizeObserver === 'undefined') return null;
    return new ResizeObserver((entries) => {
      setHeights((previous) => {
        let next: Map<string, number> | undefined;
        for (const entry of entries) {
          const id = entry.target.getAttribute('data-node-id');
          const height = entry.borderBoxSize[0]?.blockSize;
          if (id && height && height !== previous.get(id)) {
            next ??= new Map(previous);
            next.set(id, height);
          }
        }
        return next ?? previous;
      });
    });
  });
  const measure = useCallback(
    (element: HTMLButtonElement | null) => {
      if (!element || !observer) return;
      observer.observe(element, { box: 'border-box' });
      return () => {
        observer.unobserve(element);
      };
    },
    [observer],
  );

  const available = width > 0 ? (width - FIT_PADDING * 2) / MIN_READABLE_ZOOM : Infinity;
  const positions = useMemo(
    () => displayPositions(doc, heights, available),
    [available, doc, heights],
  );
  const boxes = useMemo(() => {
    const result: Record<string, Rect> = {};
    for (const [id, point] of Object.entries(positions)) {
      result[id] = { ...point, width: NODE_WIDTH, height: heights.get(id) ?? NODE_HEIGHT };
    }
    return result;
  }, [heights, positions]);
  const routes = useMemo(() => routeEdges(doc.body, boxes), [doc.body, boxes]);
  const bounds = useMemo(() => contentBounds(boxes, routes), [boxes, routes]);
  const placeBlock = useCallback<PlaceBlock>(
    (anchor) => nextBlockPlacement(boxes, anchor, heights),
    [boxes, heights],
  );
  return { measure, positions, boxes, routes, bounds, placeBlock };
}

import type { ProcessBody } from '@/api';
import { layoutBody } from './auto-layout';
import {
  COLUMN_GAP,
  GRID,
  NODE_HEIGHT,
  NODE_WIDTH,
  ROW_GAP,
  type CanvasDoc,
  type Point,
  type Rect,
} from './types';

function freePosition(at: Point, boxes: readonly Rect[], height: number): Point {
  let x = at.x;
  for (const box of [...boxes].sort((a, b) => a.x - b.x)) {
    if (box.y + box.height <= at.y || box.y >= at.y + height) continue;
    if (x + NODE_WIDTH <= box.x || box.x + box.width <= x) continue;
    x = Math.ceil((box.x + box.width + COLUMN_GAP) / GRID) * GRID;
  }
  return { x, y: at.y };
}

export type PlaceBlock = (anchorId: string | undefined) => Point;

/** Unmeasured cards can grow downwards. Place beside them, never inside their column. */
export function nextBlockPlacement(
  boxes: Readonly<Record<string, Rect>>,
  anchorId: string | undefined,
  measured: ReadonlyMap<string, number>,
) {
  const anchor = anchorId ? boxes[anchorId] : undefined;
  const occupied = Object.entries(boxes).map(([id, box]) =>
    measured.has(id) ? box : { ...box, height: Infinity },
  );
  // Adding a second node reveals the start/finish row on the first card.
  const gap = occupied.length === 1 ? ROW_GAP * 2 : ROW_GAP;
  const at = anchor
    ? {
        x: Math.round(anchor.x / GRID) * GRID,
        y:
          Math.ceil(
            (anchor.y + (anchorId && measured.has(anchorId) ? anchor.height + gap : 0)) / GRID,
          ) * GRID,
      }
    : { x: 0, y: 0 };
  return freePosition(at, occupied, Infinity);
}

function conflictingPins(positions: Readonly<Record<string, Point>>) {
  const pins = new Map<string, string>();
  const conflicts = new Set<string>();
  for (const [id, { x, y }] of Object.entries(positions)) {
    const key = `${String(x)},${String(y)}`;
    const other = pins.get(key);
    if (other !== undefined) {
      conflicts.add(other);
      conflicts.add(id);
    }
    pins.set(key, id);
  }
  return conflicts;
}

/** Reflow only components with conflicting pins, not independent insertions. */
export function displayPositions(
  doc: CanvasDoc,
  heights: ReadonlyMap<string, number>,
  available: number,
) {
  if (doc.layout === 'manual') return doc.positions;
  if (doc.layout === 'auto') return layoutBody(doc.body, heights, available);
  const projected = conflictingPins(doc.positions);
  if (!projected.size) return doc.positions;
  const adjacent = new Map(doc.body.nodes.map(({ id }) => [id, [] as string[]]));
  for (const { from, to } of doc.body.edges) {
    if (to === null) continue;
    adjacent.get(from)?.push(to);
    adjacent.get(to)?.push(from);
  }
  for (const id of projected) {
    for (const neighbour of adjacent.get(id) ?? []) projected.add(neighbour);
  }
  const nodes = doc.body.nodes.filter(({ id }) => projected.has(id));
  const layout = layoutBody({ ...doc.body, nodes }, heights, available);
  const result = { ...doc.positions };
  const occupied = Object.entries(result).flatMap(([id, point]) =>
    projected.has(id)
      ? []
      : [{ ...point, width: NODE_WIDTH, height: heights.get(id) ?? NODE_HEIGHT }],
  );
  if (!occupied.length) return layout;
  for (const [id, point] of Object.entries(layout)) {
    const height = heights.get(id) ?? NODE_HEIGHT;
    const placed = freePosition(point, occupied, height);
    result[id] = placed;
    occupied.push({ ...placed, width: NODE_WIDTH, height });
  }
  return result;
}

/**
 * Build the canvas document: positions come from `node.ui` when the body
 * carries one, and from the layered layout otherwise.
 */
export function bodyToDoc(body: ProcessBody): CanvasDoc {
  const layout = layoutBody(body);
  const positions: Record<string, Point> = {};
  const occupied: Rect[] = [];
  let mode: CanvasDoc['layout'] = 'auto';
  for (const node of body.nodes) {
    if (!node.ui) continue;
    const { x, y } = node.ui;
    positions[node.id] = { x, y };
    occupied.push({ x, y, width: NODE_WIDTH, height: NODE_HEIGHT });
    if (x !== layout[node.id]?.x || y !== layout[node.id]?.y) mode = 'manual';
  }
  if (mode === 'auto') return { body, positions: layout, layout: mode };
  if (conflictingPins(positions).size) mode = 'projected';
  // Reserve every author pin first, including pins later in nodes order.
  for (const node of body.nodes) {
    const at = layout[node.id];
    if (node.ui || !at) continue;
    const point = freePosition(at, occupied, NODE_HEIGHT);
    positions[node.id] = point;
    occupied.push({ ...point, width: NODE_WIDTH, height: NODE_HEIGHT });
  }
  return { body, positions, layout: mode };
}

/**
 * Serialize the canvas back to a body. Node order and every non-position key
 * are preserved; `ui` is written rounded to whole pixels. Edges are untouched.
 */
export function docToBody(doc: CanvasDoc): ProcessBody {
  return {
    ...doc.body,
    nodes: doc.body.nodes.map((node) => {
      const point = doc.positions[node.id];
      if (!point) return node;
      return { ...node, ui: { x: Math.round(point.x), y: Math.round(point.y) } };
    }),
  };
}

import type { ProcessBody } from '@/api';
import { CANVAS_PADDING, COLUMN_GAP, ROW_GAP, type Point, type ProcessEdge } from './types';

/**
 * Deterministic layered layout, left to right:
 *
 * - `start` sits in the first column; BFS discovery assigns every reachable
 *   node to the next column, so a branch takes the same column as its
 *   siblings and spreads vertically.
 * - The BFS visited set makes cycles and back-edges finite; a node keeps the
 *   first (shortest) column it was discovered in.
 * - Nodes unreachable from `start` are orphaned and placed in one trailing
 *   column, in declaration order.
 *
 * Within a column, nodes keep `nodes` declaration order — layout never
 * reorders the body and declaration order does not authorize output reads.
 */
/** Adjacency of forward edges: children per node, deduplicated, self-loops dropped. */
function buildChildren(
  nodes: ProcessBody['nodes'],
  edges: readonly ProcessEdge[],
  ids: ReadonlySet<string>,
): Map<string, string[]> {
  const children = new Map<string, string[]>();
  for (const node of nodes) children.set(node.id, []);
  for (const edge of edges) {
    if (edge.to === null || edge.from === edge.to) continue;
    const list = children.get(edge.from);
    if (!list || !ids.has(edge.to) || list.includes(edge.to)) continue;
    list.push(edge.to);
  }
  return children;
}

/** BFS discovery: shortest-column index for every node reachable from `startId`. */
function assignColumns(
  children: ReadonlyMap<string, string[]>,
  startId: string,
): Map<string, number> {
  const column = new Map<string, number>();
  column.set(startId, 0);
  const queue: string[] = [startId];
  while (queue.length > 0) {
    const current = queue.shift();
    if (current === undefined) break;
    const nextColumn = (column.get(current) ?? 0) + 1;
    for (const child of children.get(current) ?? []) {
      if (column.has(child)) continue;
      column.set(child, nextColumn);
      queue.push(child);
    }
  }
  return column;
}

/** Places every node by column and row; unreachable nodes get a trailing column. */
function placeNodes(
  nodes: ProcessBody['nodes'],
  column: ReadonlyMap<string, number>,
): Map<string, Point> {
  const buckets = new Map<number, string[]>();
  const orphans: string[] = [];
  for (const node of nodes) {
    const index = column.get(node.id);
    if (index === undefined) {
      orphans.push(node.id);
      continue;
    }
    const bucket = buckets.get(index);
    if (bucket) bucket.push(node.id);
    else buckets.set(index, [node.id]);
  }

  const positions = new Map<string, Point>();
  const sortedColumns = [...buckets.keys()].sort((a, b) => a - b);
  for (const index of sortedColumns) {
    (buckets.get(index) ?? []).forEach((id, row) => {
      positions.set(id, {
        x: CANVAS_PADDING + index * COLUMN_GAP,
        y: CANVAS_PADDING + row * ROW_GAP,
      });
    });
  }

  const orphanColumn = (sortedColumns.at(-1) ?? -1) + 1;
  orphans.forEach((id, row) => {
    positions.set(id, {
      x: CANVAS_PADDING + orphanColumn * COLUMN_GAP,
      y: CANVAS_PADDING + row * ROW_GAP,
    });
  });

  return positions;
}

function layeredLayout(
  nodes: ProcessBody['nodes'],
  edges: readonly ProcessEdge[],
  start: string,
): Map<string, Point> {
  const first = nodes[0];
  if (!first) return new Map<string, Point>();

  const ids = new Set(nodes.map((node) => node.id));
  const children = buildChildren(nodes, edges, ids);
  const startId = ids.has(start) ? start : first.id;
  return placeNodes(nodes, assignColumns(children, startId));
}

/** Positions for every node of a body, ignoring any `node.ui`. */
export function layoutBody(body: ProcessBody): Record<string, Point> {
  const laidOut = layeredLayout(body.nodes, body.edges, body.start);
  const positions: Record<string, Point> = {};
  for (const node of body.nodes) {
    const point = laidOut.get(node.id);
    if (point) positions[node.id] = point;
  }
  return positions;
}

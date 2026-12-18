import type { ProcessBody } from '@/api';
import {
  CANVAS_PADDING,
  COLUMN_GAP,
  GRID,
  NODE_HEIGHT,
  NODE_WIDTH,
  ROW_GAP,
  type Point,
} from './types';

/**
 * Keep each split in transition order. A join follows its deepest predecessor;
 * a link back to an ancestor does not introduce another level.
 */
function layers(start: string, children: Map<string, string[]>): string[][] {
  const visited = new Set<string>();
  const rows: string[][] = [];
  for (const root of [start, ...children.keys()]) {
    if (visited.has(root) || !children.has(root)) continue;
    const stack = [{ id: root, next: 0 }];
    const order: string[] = [];
    const finished: string[] = [];
    while (stack.length) {
      const current = stack.at(-1);
      if (!current) break;
      if (current.next === 0) {
        visited.add(current.id);
        order.push(current.id);
      }
      const next = children.get(current.id)?.[current.next++];
      if (next === undefined) {
        finished.push(current.id);
        stack.pop();
      } else if (!visited.has(next)) {
        stack.push({ id: next, next: 0 });
      }
    }

    const depth = new Map(order.map((id) => [id, rows.length]));
    const placed = new Set<string>();
    for (const id of finished.reverse()) {
      placed.add(id);
      const level = depth.get(id) ?? 0;
      for (const child of children.get(id) ?? []) {
        const previous = depth.get(child);
        if (previous !== undefined && !placed.has(child)) {
          depth.set(child, Math.max(level + 1, previous));
        }
      }
    }
    for (const id of order) (rows[depth.get(id) ?? 0] ??= []).push(id);
  }
  return rows;
}

/** Wrap independent chains together, not all parents followed by all children. */
function wrapLevels(
  levels: string[][],
  children: Map<string, string[]>,
  capacity: number,
): string[][] {
  const rows: string[][] = [];
  for (let level = 0; level < levels.length; level++) {
    const ids = levels[level];
    if (!ids) continue;
    if (ids.length <= capacity) {
      rows.push(ids);
      continue;
    }
    const columns = Math.ceil(ids.length / Math.ceil(ids.length / capacity));
    const band = [ids];
    let tail = ids;
    for (let next = levels[level + 1]; next?.length === ids.length; next = levels[level + 1]) {
      if (
        !tail.every((id, i) => {
          const targets = children.get(id);
          return targets?.length === 1 && targets[0] === next[i];
        })
      )
        break;
      band.push(next);
      tail = next;
      level++;
    }
    for (let i = 0; i < ids.length; i += columns) {
      for (const row of band) rows.push(row.slice(i, i + columns));
    }
  }
  return rows;
}

/** Project the same graph for storage or for a measured canvas. Never reorder the body. */
export function layoutBody(
  body: ProcessBody,
  heights: ReadonlyMap<string, number> = new Map(),
  available = Infinity,
): Record<string, Point> {
  const pitch = NODE_WIDTH + COLUMN_GAP;
  const capacity = Math.max(1, Math.floor((available + COLUMN_GAP) / pitch));
  const children = new Map<string, string[]>(body.nodes.map(({ id }) => [id, []]));
  const labelledTargets = new Set<string>();
  const incoming = new Map<string, number>();
  const ends = new Set<string>();
  for (const { from, to, when } of body.edges) {
    if (to === null) {
      ends.add(from);
    } else if (children.has(to)) {
      children.get(from)?.push(to);
      incoming.set(to, (incoming.get(to) ?? 0) + 1);
      if (when) labelledTargets.add(to);
    }
  }

  const rows = wrapLevels(layers(body.start, children), children, capacity);
  const widest = rows.reduce((max, row) => Math.max(max, row.length), 0);
  const positions: Record<string, Point> = {};
  let y = CANVAS_PADDING;
  for (const [index, row] of rows.entries()) {
    const x = CANVAS_PADDING + (pitch * (widest - row.length)) / 2;
    let height = 0;
    for (const [i, id] of row.entries()) {
      positions[id] = { x: x + i * pitch, y };
      height = Math.max(height, heights.get(id) ?? NODE_HEIGHT);
    }
    const branchEnd = row.some((id) => ends.has(id) && children.get(id)?.length);
    const labelled = rows[index + 1]?.some((id) => labelledTargets.has(id));
    // At a join the condition belongs under its predecessor, before the turn.
    const join = row.some((id) =>
      children.get(id)?.some((to) => labelledTargets.has(to) && (incoming.get(to) ?? 0) > 1),
    );
    const gap = join ? (branchEnd ? 144 : 104) : branchEnd ? 104 : labelled ? 80 : ROW_GAP;
    y += Math.ceil(height / GRID) * GRID + gap;
  }
  return positions;
}

import type { ProcessBody } from '@/api';
import type { Point, Rect } from './types';

function required<T>(value: T | null | undefined): T {
  if (value == null) throw new Error('Missing geometry value');
  return value;
}

type BodyEdge = ProcessBody['edges'][number];

/** Fork split: a named outcome keeps room for its caption. */
function splitOffset(ending: BodyEdge | undefined): number {
  if (!ending) return 10;
  return ending.when ? 84 : 64;
}

/** Top of a branch caption: wider forks start below the fork split. */
function branchOffset(splitY: number, forks: boolean, hasEnding: boolean): number {
  if (forks) return splitY + 26;
  return hasEnding ? splitY + 12 : 28;
}

/** Caption band: a destination label is one line, a bare branch reserves two. */
function captionHeight(target: Rect | undefined, edge: BodyEdge): number {
  if (target) return 24;
  return edge.when ? 44 : 24;
}

export interface EdgeGeometry {
  points: readonly Point[];
  path: string;
  label: Point;
  labelBounds?: Rect;
  from: Point;
  to: Point;
  isBackEdge: boolean;
  isSelfLoop: boolean;
}

export function portOut(box: Rect): Point {
  return { x: box.x + box.width / 2, y: box.y + box.height };
}

export function portIn(box: Rect): Point {
  return { x: box.x + box.width / 2, y: box.y };
}

export function roundedOrthogonalPath(points: readonly Point[], radius = 8): string {
  const clean = points.filter(
    (p, i) => i === 0 || p.x !== points[i - 1]?.x || p.y !== points[i - 1]?.y,
  );
  const first = clean[0];
  if (!first) return '';
  const commands = [`M ${String(first.x)} ${String(first.y)}`];
  for (let i = 1; i < clean.length - 1; i += 1) {
    const a = required(clean[i - 1]);
    const b = required(clean[i]);
    const c = required(clean[i + 1]);
    const before = Math.hypot(b.x - a.x, b.y - a.y);
    const after = Math.hypot(c.x - b.x, c.y - b.y);
    const r = Math.min(radius, before / 2, after / 2);
    commands.push(
      `L ${String(b.x - ((b.x - a.x) * r) / before)} ${String(b.y - ((b.y - a.y) * r) / before)}`,
      `Q ${String(b.x)} ${String(b.y)} ${String(b.x + ((c.x - b.x) * r) / after)} ${String(b.y + ((c.y - b.y) * r) / after)}`,
    );
  }
  if (clean.length > 1) {
    const last = required(clean.at(-1));
    commands.push(`L ${String(last.x)} ${String(last.y)}`);
  }
  return commands.join(' ');
}

const clearance = 16;
function intersects(a: Rect, b: Rect, gap = 0): boolean {
  return (
    a.x < b.x + b.width + gap &&
    a.x + a.width + gap > b.x &&
    a.y < b.y + b.height + gap &&
    a.y + a.height + gap > b.y
  );
}
function segmentClear(a: Point, b: Point, cards: readonly Rect[]): boolean {
  return cards.every((r) => {
    if (a.x === b.x)
      return !(
        a.x > r.x &&
        a.x < r.x + r.width &&
        Math.max(a.y, b.y) > r.y &&
        Math.min(a.y, b.y) < r.y + r.height
      );
    return !(
      a.y > r.y &&
      a.y < r.y + r.height &&
      Math.max(a.x, b.x) > r.x &&
      Math.min(a.x, b.x) < r.x + r.width
    );
  });
}

// Try a fixed number of obstacle-derived corridors, rather than a Cartesian visibility grid.
function detour(start: Point, end: Point, cards: readonly Rect[], lane: number): Point[] | null {
  const margin = clearance + lane * 14;
  const clear = (points: readonly Point[]) =>
    points.every((p, i) => i === 0 || segmentClear(required(points[i - 1]), p, cards));
  // Most returns and wrapped branches only need one free vertical channel.
  const channels = new Set<number>();
  const top = Math.min(start.y, end.y);
  const bottom = Math.max(start.y, end.y);
  for (const card of cards) {
    if (card.y >= bottom || card.y + card.height <= top) continue;
    channels.add(card.x - margin);
    channels.add(card.x + card.width + margin);
  }
  const distance = (x: number) => Math.abs(x - start.x) + Math.abs(x - end.x);
  // On a single-column canvas, do not draw the return on top of the bypass.
  const direction = end.y < start.y ? -1 : 1;
  for (const x of [...channels]
    .sort((a, b) => distance(a) - distance(b) || direction * (a - b))
    .slice(0, 12)) {
    const route = [start, { x, y: start.y }, { x, y: end.y }, end];
    if (clear(route)) return route;
  }
  const nearest = [...cards]
    .sort((a, b) => {
      const distance = (r: Rect) => Math.min(Math.abs(r.y - start.y), Math.abs(r.y - end.y));
      return distance(a) - distance(b);
    })
    .slice(0, 8);
  const xs = [start.x, end.x, ...nearest.flatMap((r) => [r.x - margin, r.x + r.width + margin])];
  const ys = [start.y, end.y, ...nearest.flatMap((r) => [r.y - margin, r.y + r.height + margin])];
  const paths: Point[][] = [
    [start, { x: start.x, y: end.y }, end],
    [start, { x: end.x, y: start.y }, end],
    ...xs.map((x) => [start, { x, y: start.y }, { x, y: end.y }, end]),
    ...ys.map((y) => [start, { x: start.x, y }, { x: end.x, y }, end]),
  ];
  // Extra bends allow a corridor to go around both endpoint rows.
  for (const x of xs) {
    for (const y of ys) {
      paths.push(
        [start, { x: start.x, y }, { x, y }, { x, y: end.y }, end],
        [start, { x, y: start.y }, { x, y }, { x: end.x, y }, end],
      );
    }
  }
  const valid = paths.filter(clear);
  const length = (points: Point[]) =>
    points
      .slice(1)
      .reduce(
        (sum, p, i) =>
          sum + Math.abs(p.x - required(points[i]).x) + Math.abs(p.y - required(points[i]).y),
        0,
      );
  valid.sort((a, b) => length(a) - length(b));
  return valid[0] ?? null;
}

/** Share one card's width between outgoing paths before their first bend.
 * A default path only needs a stroke; the other lanes keep room for text. */
function branchSlot(
  branches: ProcessBody['edges'],
  edge: ProcessBody['edges'][number],
  source: Rect,
  boxes: Readonly<Record<string, Rect>>,
) {
  const ordered = branches
    .slice()
    .sort((a, b) => (boxes[a.to ?? '']?.x ?? 0) - (boxes[b.to ?? '']?.x ?? 0));
  const count = ordered.filter((branch) => branch.when).length;
  const step = Math.min(24, source.width / ordered.length);
  const pitch = (source.width - (ordered.length - count) * step) / count;
  let x = source.x;
  for (const branch of ordered) {
    const size = branch.when ? pitch : step;
    if (branch === edge) return { x: x + size / 2, width: Math.max(1, size - 8) };
    x += size;
  }
  throw new Error('Missing outgoing branch');
}

export function routeEdges(
  body: ProcessBody,
  boxes: Readonly<Record<string, Rect>>,
): (EdgeGeometry | null)[] {
  const cards = Object.values(boxes);
  const labels: Rect[] = [];
  const counts = new Map<string, number>();
  const joins = new Map<string, number>();
  const siblings = new Map<string, ProcessBody['edges']>();
  for (const edge of body.edges) {
    if (edge.to !== null) joins.set(edge.to, (joins.get(edge.to) ?? 0) + 1);
    const group = siblings.get(edge.from) ?? [];
    group.push(edge);
    siblings.set(edge.from, group);
  }
  return body.edges.map((edge) => {
    const source = boxes[edge.from];
    const target = edge.to === null ? undefined : boxes[edge.to];
    if (!source || (edge.to !== null && !target)) return null;
    const group = required(siblings.get(edge.from));
    if (edge.to === null && group.length === 1 && !edge.when) return null;
    const branches = group.filter((branch) => branch.to !== null);
    // A fork into a private destination and a longer bypass has space for
    // full captions at the destination and on the bypass itself.
    const labelledJoin =
      branches.some((branch) => branch.when) &&
      branches.every(
        (branch) => !branch.when || (branch.to !== null && (joins.get(branch.to) ?? 0) > 1),
      );
    const key = `${edge.from}:${edge.to ?? ''}`;
    const lane = counts.get(key) ?? 0;
    counts.set(key, lane + 1);
    const from = portOut(source);
    let to: Point;
    let points: Point[];
    let path: string;
    let label: Point;
    let labelBounds: Rect | undefined;
    const isSelfLoop = edge.to === edge.from;
    const isBackEdge = !!target && !isSelfLoop && target.y <= source.y;
    const ending = group.find((branch) => branch.to === null);
    const splitY = splitOffset(ending);
    const offset = branchOffset(splitY, branches.length > 1, ending !== undefined);
    const slot =
      labelledJoin && target && target.y - from.y >= offset + 28
        ? branchSlot(branches, edge, source, boxes)
        : undefined;
    const width = Math.min(
      192,
      slot?.width ?? Infinity,
      Math.max(target ? 48 : 56, (edge.when?.length ?? 0) * 7.5 + 16),
    );
    const height = captionHeight(target, edge);
    const bounds = (p: Point): Rect => ({ x: p.x - width / 2, y: p.y - height / 2, width, height });
    const clearLabel = (p: Point) =>
      [...cards, ...labels].every((r) => !intersects(bounds(p), r, 4));
    if (!target) {
      // A short branch is only drawn when it names a distinct outcome. Its arrow
      // and caption must both fit outside every actual card.
      const forks = group.flatMap(({ to }) =>
        to !== null && boxes[to] ? [portIn(boxes[to])] : [],
      );
      const straight =
        !labelledJoin &&
        new Set(forks.map((p) => p.y)).size <= 1 &&
        forks.every((p) => p.y < from.y || Math.abs(p.x - from.x) >= (width + 192) / 2 + 4);
      const side = forks.some((p) => p.x < from.x) ? 1 : -1;
      const offsets = [56, -56, 84, -84, 128, -128, 160, -160].map((x) => x * side);
      if (straight) offsets.unshift(0);
      const alternatives = offsets.map((offset) => {
        const x = from.x + offset;
        const tip = { x, y: from.y + (offset === 0 && forks.some((p) => p.y > from.y) ? 56 : 28) };
        const route = [from, { x: from.x, y: from.y + 10 }, { x, y: from.y + 10 }, tip];
        const center = { x, y: tip.y + height / 2 + 4 };
        return { tip, route, center };
      });
      const candidate = alternatives.find(
        ({ route, center }) =>
          route.slice(1).every((p, i) => segmentClear(required(route[i]), p, cards)) &&
          clearLabel(center),
      );
      const exit = candidate ?? required(alternatives[0]);
      to = exit.tip;
      points = exit.route;
      path = roundedOrthogonalPath(points);
      label = exit.center;
      labelBounds = bounds(label);
    } else {
      to = portIn(target);
      const gap = to.y - from.y;
      const hull: Rect = {
        x: Math.min(from.x, to.x) - clearance,
        y: from.y,
        width: Math.abs(from.x - to.x) + 2 * clearance,
        height: gap,
      };
      const direct =
        gap >= 32 &&
        !cards.some((card) => card !== source && card !== target && intersects(hull, card));
      const converging = edge.to !== null && (joins.get(edge.to) ?? 0) > 1;
      // Fork labels use their destinations. At a join those would all occupy
      // the same point, so label each incoming branch before it bends instead.
      const sourceLabel = slot && { x: slot.x, y: from.y + offset };
      let laneLabel = edge.when && sourceLabel && clearLabel(sourceLabel) ? sourceLabel : undefined;
      const start = { x: sourceLabel?.x ?? from.x, y: (sourceLabel ?? from).y + clearance };
      const prefix =
        start.x === from.x
          ? [from]
          : [from, { x: from.x, y: from.y + splitY }, { x: start.x, y: from.y + splitY }];
      if (direct && lane === 0) {
        const stem = edge.when && !laneLabel ? Math.min(48, gap / 2) : Math.min(12, gap / 4);
        const join = { x: to.x, y: to.y - stem };
        const bend = slot ? start : from;
        const turn = (join.y - bend.y) * 0.62;
        const c1 = { x: bend.x, y: bend.y + turn };
        const c2 = { x: join.x, y: join.y - turn };
        const stemPath = [...prefix, bend];
        points = [...stemPath, c1, c2, join, to];
        path = `${roundedOrthogonalPath(stemPath)} C ${String(c1.x)} ${String(c1.y)}, ${String(c2.x)} ${String(c2.y)}, ${String(join.x)} ${String(join.y)} L ${String(to.x)} ${String(to.y)}`;
      } else {
        const end = { x: to.x, y: to.y - (edge.when && !converging ? 48 : clearance) };
        if (!segmentClear(end, to, cards)) end.y = to.y - clearance;
        const route = detour(start, end, cards, lane);
        if (route && !laneLabel && converging && edge.when && route.length === 4) {
          // A skipped tier and a direct predecessor can share the same target.
          // Put the bypass condition on its own track, not on the final stem.
          const turn = required(route[1]);
          const x = turn.x + Math.sign(turn.x - end.x) * (width / 2);
          const p = { x, y: (start.y + end.y) / 2 };
          if (
            clearLabel(p) &&
            segmentClear({ x, y: start.y }, { x, y: end.y }, cards) &&
            segmentClear(start, { x, y: start.y }, cards) &&
            segmentClear({ x, y: end.y }, end, cards)
          ) {
            route[1] = { x, y: start.y };
            route[2] = { x, y: end.y };
            laneLabel = p;
          }
        }
        // While dragging, a port can be inside another card. The transition
        // still exists and must not disappear or turn its source into a leaf.
        points = [...prefix, ...(route ?? [start, { x: start.x, y: end.y }, end]), to];
        path = roundedOrthogonalPath(points);
      }
      label = laneLabel ?? { x: to.x, y: to.y - 32 };
      if (edge.when) {
        const candidates = [label, ...points.slice(1, -1).reverse()];
        const chosen = candidates.find(clearLabel);
        if (chosen) label = chosen;
        else {
          // A packed manual join may not leave even one free point on the
          // original route. Continue the branch around the nearest free side.
          const occupied = [...cards, ...labels];
          const left = Math.min(...occupied.map((r) => r.x)) - width / 2 - clearance;
          const right = Math.max(...occupied.map((r) => r.x + r.width)) + width / 2 + clearance;
          const x = from.x - left < right - from.x ? left : right;
          const end = { x: to.x, y: to.y - clearance };
          label = { x, y: (start.y + end.y) / 2 };
          points = [...prefix, start, { x, y: start.y }, { x, y: end.y }, end, to];
          path = roundedOrthogonalPath(points);
        }
        labelBounds = bounds(label);
      }
    }
    if (labelBounds) labels.push(labelBounds);
    return {
      points,
      path,
      label,
      ...(labelBounds ? { labelBounds } : {}),
      from,
      to,
      isBackEdge,
      isSelfLoop,
    };
  });
}

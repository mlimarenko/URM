import { NODE_HEIGHT, NODE_WIDTH, type Point } from './types';

const EDGE_CORNER_RADIUS = 8;
export const BACK_EDGE_LANE_OFFSET = 48;
export const SELF_LOOP_OFFSET = 40;

export interface EdgeGeometry {
  points: readonly Point[];
  /** Rounded orthogonal SVG path (`d` attribute). */
  path: string;
  /** Midpoint of the longest segment, for the `when` label. */
  label: Point;
  from: Point;
  to: Point;
  /** Target is not to the right of the source; routed through a lane. */
  isBackEdge: boolean;
  isSelfLoop: boolean;
}

export interface EdgeGeometryOptions {
  /** Explicit self-loop; same-position endpoints also imply one. */
  selfLoop?: boolean;
  /** Extra side lane for parallel back edges. */
  lane?: number;
}

/** Output port: right edge, vertically centred. */
export function portOut(position: Point): Point {
  return { x: position.x + NODE_WIDTH, y: position.y + NODE_HEIGHT / 2 };
}

/** Input port: left edge, vertically centred. */
export function portIn(position: Point): Point {
  return { x: position.x, y: position.y + NODE_HEIGHT / 2 };
}

function dedupePoints(points: readonly Point[]): Point[] {
  const result: Point[] = [];
  for (const point of points) {
    const previous = result.at(-1);
    if (!previous) {
      result.push(point);
      continue;
    }
    if (previous.x !== point.x || previous.y !== point.y) result.push(point);
  }
  return result;
}

/** Orthogonal polyline with rounded corners, as an SVG path. */
export function roundedOrthogonalPath(
  points: readonly Point[],
  radius: number = EDGE_CORNER_RADIUS,
): string {
  const clean = dedupePoints(points);
  const first = clean[0];
  if (!first) return '';
  if (clean.length === 1) return `M ${String(first.x)} ${String(first.y)}`;

  const commands = [`M ${String(first.x)} ${String(first.y)}`];
  for (let index = 1; index < clean.length - 1; index += 1) {
    const previous = clean[index - 1];
    const current = clean[index];
    const next = clean[index + 1];
    if (!previous || !current || !next) break;

    const before = Math.hypot(current.x - previous.x, current.y - previous.y);
    const after = Math.hypot(next.x - current.x, next.y - current.y);
    const corner = Math.min(radius, before / 2, after / 2);
    if (corner <= 0.5) {
      commands.push(`L ${String(current.x)} ${String(current.y)}`);
      continue;
    }

    const entry: Point = {
      x: current.x - ((current.x - previous.x) / before) * corner,
      y: current.y - ((current.y - previous.y) / before) * corner,
    };
    const exit: Point = {
      x: current.x + ((next.x - current.x) / after) * corner,
      y: current.y + ((next.y - current.y) / after) * corner,
    };
    commands.push(
      `L ${String(entry.x)} ${String(entry.y)}`,
      `Q ${String(current.x)} ${String(current.y)} ${String(exit.x)} ${String(exit.y)}`,
    );
  }
  const last = clean.at(-1);
  if (last) commands.push(`L ${String(last.x)} ${String(last.y)}`);
  return commands.join(' ');
}

/** Midpoint of the longest segment of a polyline. */
export function midpoint(points: readonly Point[]): Point {
  const clean = dedupePoints(points);
  const first = clean[0];
  if (!first) return { x: 0, y: 0 };
  if (clean.length === 1) return { x: first.x, y: first.y };

  let bestIndex = 0;
  let bestLength = -1;
  for (let index = 0; index < clean.length - 1; index += 1) {
    const start = clean[index];
    const end = clean[index + 1];
    if (!start || !end) continue;
    const length = Math.hypot(end.x - start.x, end.y - start.y);
    if (length > bestLength) {
      bestLength = length;
      bestIndex = index;
    }
  }
  const start = clean[bestIndex] ?? first;
  const end = clean[bestIndex + 1] ?? start;
  return { x: (start.x + end.x) / 2, y: (start.y + end.y) / 2 };
}

function selfLoopPoints(node: Point, out: Point, inn: Point): Point[] {
  const topY = node.y - SELF_LOOP_OFFSET;
  return [
    out,
    { x: out.x + SELF_LOOP_OFFSET, y: out.y },
    { x: out.x + SELF_LOOP_OFFSET, y: topY },
    { x: node.x - SELF_LOOP_OFFSET, y: topY },
    { x: node.x - SELF_LOOP_OFFSET, y: inn.y },
    inn,
  ];
}

function forwardPoints(out: Point, inn: Point): Point[] {
  const laneX = (out.x + inn.x) / 2;
  return [out, { x: laneX, y: out.y }, { x: laneX, y: inn.y }, inn];
}

function backEdgePoints(out: Point, inn: Point, lane: number): Point[] {
  const stemX = inn.x - BACK_EDGE_LANE_OFFSET;
  const laneY = Math.max(out.y, inn.y) + BACK_EDGE_LANE_OFFSET * (lane + 1);
  return [out, { x: out.x, y: laneY }, { x: stemX, y: laneY }, { x: stemX, y: inn.y }, inn];
}

/** Orthogonal waypoints for one edge: self-loop, back edge or forward run. */
function edgePoints(
  from: Point,
  to: Point,
  out: Point,
  inn: Point,
  lane: number,
  isSelfLoop: boolean,
): Point[] {
  if (isSelfLoop) return selfLoopPoints(from, out, inn);
  if (to.x <= from.x) return backEdgePoints(out, inn, lane);
  return forwardPoints(out, inn);
}

/**
 * Orthogonal geometry for one edge. Forward edges cross between the columns;
 * back edges (target not to the right) drop below both nodes into a side lane;
 * a self-loop wraps around the top of its node.
 */
export function edgeGeometry(
  from: Point,
  to: Point,
  options: EdgeGeometryOptions = {},
): EdgeGeometry {
  const out = portOut(from);
  const inn = portIn(to);
  const isSelfLoop = options.selfLoop === true || (from.x === to.x && from.y === to.y);

  const points = edgePoints(from, to, out, inn, options.lane ?? 0, isSelfLoop);

  return {
    points,
    path: roundedOrthogonalPath(points),
    label: midpoint(points),
    from: out,
    to: inn,
    isBackEdge: !isSelfLoop && to.x <= from.x,
    isSelfLoop,
  };
}

/** Terminal branches use their own source-boundary exit, never a node's input port. */
export function terminalEdgeGeometry(
  source: Point,
  ordinal: number,
  cards: readonly Point[],
  routes: readonly EdgeGeometry[],
): EdgeGeometry | null {
  const candidates: Point[][] = [];
  const offsets = Array.from({ length: 8 }, (_, index) => 24 + ((index + ordinal) % 8) * 24);
  for (const offset of offsets) {
    const x = source.x + offset;
    candidates.push(
      [
        { x, y: source.y + NODE_HEIGHT + 8 },
        { x, y: source.y + NODE_HEIGHT + 48 },
      ],
      [
        { x, y: source.y - 8 },
        { x, y: source.y - 48 },
      ],
    );
  }
  for (const offset of [16, 56]) {
    const y = source.y + offset;
    candidates.push(
      [
        { x: source.x - 8, y },
        { x: source.x - 48, y },
      ],
      [
        { x: source.x + NODE_WIDTH + 8, y },
        { x: source.x + NODE_WIDTH + 48, y },
      ],
    );
  }
  const intersects = (
    from: Point,
    to: Point,
    left: number,
    top: number,
    right: number,
    bottom: number,
  ) =>
    Math.max(from.x, to.x) >= left &&
    Math.min(from.x, to.x) <= right &&
    Math.max(from.y, to.y) >= top &&
    Math.min(from.y, to.y) <= bottom;
  const points = candidates.find(([from, to]) => {
    if (!from || !to) return false;
    if (
      cards.some(
        (card) =>
          (card.x !== source.x || card.y !== source.y) &&
          intersects(
            from,
            to,
            card.x - 8,
            card.y - 8,
            card.x + NODE_WIDTH + 8,
            card.y + NODE_HEIGHT + 8,
          ),
      )
    )
      return false;
    return !routes.some((route) =>
      route.points.some((point, index) => {
        const next = route.points[index + 1];
        return (
          next !== undefined &&
          intersects(
            from,
            to,
            Math.min(point.x, next.x) - 14,
            Math.min(point.y, next.y) - 14,
            Math.max(point.x, next.x) + 14,
            Math.max(point.y, next.y) + 14,
          )
        );
      }),
    );
  });
  const from = points?.[0];
  const to = points?.[1];
  if (!points || !from || !to) return null;
  return {
    points,
    path: roundedOrthogonalPath(points),
    label: midpoint(points),
    from,
    to,
    isBackEdge: false,
    isSelfLoop: false,
  };
}

import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import type { ProcessBody } from '@/api';
import { layoutBody } from './auto-layout';
import { portIn, portOut, roundedOrthogonalPath, routeEdges } from './edge-geometry';
import type { Rect } from './types';

function required<T>(value: T | null | undefined): T {
  if (value == null) throw new Error('Missing test value');
  return value;
}
const boxes: Record<string, Rect> = {
  a: { x: 132, y: 0, width: 224, height: 52 },
  b: { x: 0, y: 132, width: 224, height: 64 },
  c: { x: 264, y: 132, width: 224, height: 52 },
  d: { x: 132, y: 264, width: 224, height: 52 },
};
function body(edges: ProcessBody['edges']): ProcessBody {
  return {
    schema_version: 1,
    start: 'a',
    nodes: Object.keys(boxes).map((id) => ({ id, type: 'set' as const, values: {} })),
    edges,
  };
}
function crosses(points: readonly { x: number; y: number }[], card: Rect): boolean {
  return points.slice(1).some((b, i) => {
    const a = required(points[i]);
    return a.x === b.x
      ? a.x > card.x &&
          a.x < card.x + card.width &&
          Math.max(a.y, b.y) > card.y &&
          Math.min(a.y, b.y) < card.y + card.height
      : a.y === b.y &&
          a.y > card.y &&
          a.y < card.y + card.height &&
          Math.max(a.x, b.x) > card.x &&
          Math.min(a.x, b.x) < card.x + card.width;
  });
}
it('curves a fork and merge between actual ports', () => {
  const routes = routeEdges(
    body([
      { from: 'a', to: 'b', when: 'yes' },
      { from: 'a', to: 'c', when: 'no' },
      { from: 'b', to: 'd' },
      { from: 'c', to: 'd' },
    ]),
    boxes,
  );
  expect(routes[0]?.from).toEqual(portOut(required(boxes.a)));
  expect(routes[0]?.to).toEqual(portIn(required(boxes.b)));
  expect(routes.every((route) => route?.path.includes(' C '))).toBe(true);
  expect(routes[2]?.to).toEqual(routes[3]?.to);
  expect(routes[0]?.labelBounds).not.toEqual(routes[1]?.labelBounds);
});
it('routes returns, skipped tiers and loops around cards', () => {
  const routes = routeEdges(
    body([
      { from: 'd', to: 'a' },
      { from: 'a', to: 'd' },
      { from: 'b', to: 'b' },
    ]),
    boxes,
  );
  for (const route of routes)
    for (const card of Object.values(boxes))
      expect(crosses(required(route).points, card)).toBe(false);
  expect(routes[0]?.isBackEdge).toBe(true);
  expect(routes[2]?.isSelfLoop).toBe(true);
});

it('keeps a return distinct from a forward bypass on a single-column canvas', () => {
  const card = { x: 16, width: 224, height: 54 };
  const [bypass, back] = routeEdges(
    body([
      { from: 'a', to: 'c' },
      { from: 'c', to: 'a' },
    ]),
    { a: { ...card, y: 0 }, b: { ...card, y: 120 }, c: { ...card, y: 240 } },
  );
  expect(bypass?.points.some((p) => p.x < card.x)).toBe(true);
  expect(back?.points.some((p) => p.x > card.x + card.width)).toBe(true);
});

it('reserves long labels without overlap and avoids moved blocks', () => {
  const moved = { ...boxes, c: { ...required(boxes.c), x: 160, y: 100 } };
  const routes = routeEdges(
    body([
      { from: 'a', to: 'd', when: 'a very long condition that must remain readable' },
      { from: 'a', to: 'b', when: 'another long condition' },
    ]),
    moved,
  );
  expect(crosses(required(routes[0]).points, moved.c)).toBe(false);
  const a = required(required(routes[0]).labelBounds);
  const b = required(required(routes[1]).labelBounds);
  expect(a.width).toBe(192);
  expect(
    a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y,
  ).toBe(true);
});
it('omits a lone unconditional ending, keeping meaningful original indexes', () => {
  const routes = routeEdges(
    body([
      { from: 'b', to: null },
      { from: 'a', to: null, when: 'done' },
      { from: 'a', to: 'c' },
    ]),
    boxes,
  );
  expect(routes[0]).toBeNull();
  expect(routes[1]?.labelBounds).toBeDefined();
  expect(routes[2]).not.toBeNull();
});

it('rounds corners and drops duplicate points', () => {
  expect(
    roundedOrthogonalPath([
      { x: 5, y: 5 },
      { x: 5, y: 5 },
    ]),
  ).toBe('M 5 5');
  expect(
    roundedOrthogonalPath([
      { x: 0, y: 0 },
      { x: 100, y: 0 },
      { x: 100, y: 100 },
    ]),
  ).toContain('Q 100 0 100 8');
});

it('keeps the six real template conditions in their target columns and gives the ending its own clear arrow', () => {
  const template = JSON.parse(
    readFileSync('../../templates/directory-profile-atomic.json', 'utf8'),
  ) as ProcessBody;
  const layout: Record<string, Rect> = { confirm: { x: 660, y: 0, width: 224, height: 52 } };
  const targets = template.edges.slice(0, 6).map((edge) => required(edge.to));
  targets.forEach((id, i) => {
    layout[id] = { x: i * 264, y: 156, width: 224, height: 52 };
  });
  // Simulate modest manual movements without changing the order of the columns.
  required(layout[required(targets[0])]).x -= 24;
  required(layout[required(targets[5])]).x += 24;
  const routes = routeEdges(template, layout);
  const conditions = routes.slice(0, 6);
  for (let i = 0; i < conditions.length; i += 1) {
    const route = required(conditions[i]);
    const box = required(route.labelBounds);
    expect(route.to.x).toBe(portIn(required(layout[required(targets[i])])).x);
    expect(route.label.x).toBe(route.to.x);
    expect(route.label.y).toBe(route.to.y - 32);
    expect(box).toEqual({ x: route.label.x - 96, y: route.label.y - 12, width: 192, height: 24 });
    expect(Object.values(layout).some((card) => crosses(route.points, card))).toBe(false);
    for (const prior of conditions.slice(0, i)) {
      const other = required(required(prior).labelBounds);
      expect(
        box.x + box.width <= other.x ||
          other.x + other.width <= box.x ||
          box.y + box.height <= other.y ||
          other.y + other.height <= box.y,
      ).toBe(true);
    }
  }
  const finish = required(routes[6]);
  expect(finish).not.toBeNull();
  expect(finish.labelBounds?.height).toBe(24);
  expect(finish.from).not.toEqual(finish.to);
  for (const card of Object.values(layout)) expect(crosses(finish.points, card)).toBe(false);
  expect(finish.label).toEqual({
    x: required(finish.labelBounds).x + required(finish.labelBounds).width / 2,
    y: required(finish.labelBounds).y + required(finish.labelBounds).height / 2,
  });
});

it.each([300, 540, 1200].flatMap((width) => [null, 'k'].map((fallback) => ({ width, fallback }))))(
  'separates labels at a three-way join with fallback $fallback at width $width',
  ({ width, fallback }) => {
    const graph: ProcessBody = {
      schema_version: 1,
      start: 's',
      nodes: ['s', 'l', 'm', 'r', 'j', ...(fallback ? [fallback] : [])].map((id) => ({
        id,
        type: 'action',
      })),
      edges: [
        ...['l', 'm', 'r'].map((to) => ({ from: 's', to })),
        ...['l', 'r', 'm'].flatMap((from) => [
          { from, to: 'j', when: `request.form.target == '${from}'` },
          { from, to: fallback },
        ]),
      ],
    };
    const positions = layoutBody(graph, new Map(), width);
    const cards = Object.fromEntries(
      Object.entries(positions).map(([id, point]) => [id, { ...point, width: 224, height: 54 }]),
    );
    const routes = routeEdges(graph, cards);
    const labelled = routes.filter((route) => route?.labelBounds);
    expect(labelled).toHaveLength(fallback ? 3 : 6);
    for (const route of labelled) {
      const label = required(route?.labelBounds);
      for (const other of routes) {
        if (!other || other === route) continue;
        expect(crosses(other.points, label)).toBe(false);
        const b = other.labelBounds;
        if (b)
          expect(
            label.x + label.width <= b.x ||
              b.x + b.width <= label.x ||
              label.y + label.height <= b.y ||
              b.y + b.height <= label.y,
          ).toBe(true);
      }
    }
  },
);

it('keeps the onboarding condition and the long bypass readable beside the finish', () => {
  const graph = JSON.parse(readFileSync('../../templates/onboarding.json', 'utf8')) as ProcessBody;
  const cards = Object.fromEntries(
    Object.entries(layoutBody(graph)).map(([id, point]) => [
      id,
      { ...point, width: 224, height: 54 },
    ]),
  );
  const routes = routeEdges(graph, cards);
  graph.edges.forEach((edge, index) => {
    if (!edge.when) return;
    const caption = required(routes[index]?.labelBounds);
    expect(caption.width).toBe(192);
    routes.forEach((other, otherIndex) => {
      if (other && otherIndex !== index) expect(crosses(other.points, caption)).toBe(false);
    });
  });
});

it('avoids a card blocking the first terminal exit and reserves a conditional ending', () => {
  const moved = { ...boxes, blocker: { x: 130, y: 65, width: 60, height: 50 } };
  const routes = routeEdges(
    body([
      { from: 'a', to: null, when: 'finished' },
      { from: 'a', to: 'c' },
    ]),
    moved,
  );
  const ending = routes[0];
  expect(ending).not.toBeNull();
  expect(required(ending).labelBounds?.height).toBe(44);
  expect(required(ending).to.x).toBeGreaterThan(required(ending).from.x);
  for (const card of Object.values(moved))
    expect(crosses(required(ending).points, card)).toBe(false);
});

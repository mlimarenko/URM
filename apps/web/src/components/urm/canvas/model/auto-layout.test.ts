import { describe, expect, it } from 'vitest';
import type { ProcessBody } from '@/api';
import { layoutBody } from './auto-layout';
import { GRID, NODE_HEIGHT, NODE_WIDTH, ROW_GAP, type Point } from './types';

function body(
  nodes: ProcessBody['nodes'],
  edges: ProcessBody['edges'],
  start: string,
): ProcessBody {
  return { schema_version: 1, start, nodes, edges };
}

function at(positions: Record<string, Point>, id: string): Point {
  const point = positions[id];
  if (!point) throw new Error(`no position for ${id}`);
  return point;
}

describe('layeredLayout / layoutBody', () => {
  const linear = body(
    [
      { id: 'a', type: 'action' },
      { id: 'b', type: 'set', values: {} },
    ],
    [{ from: 'a', to: 'b' }],
    'a',
  );

  const orphanBody = body(
    [
      { id: 'a', type: 'action' },
      { id: 'b', type: 'set', values: {} },
      { id: 'orphan', type: 'set', values: {} },
    ],
    [{ from: 'a', to: 'b' }],
    'a',
  );

  it('is deterministic for the same body', () => {
    expect(layoutBody(linear)).toEqual(layoutBody(linear));
  });

  it('centres the split above adjacent branches in transition order', () => {
    const positions = layoutBody(
      body(
        [
          { id: 'a', type: 'action' },
          { id: 'b', type: 'set', values: {} },
          { id: 'c', type: 'set', values: {} },
        ],
        [
          { from: 'a', to: 'b' },
          { from: 'a', to: 'c' },
        ],
        'a',
      ),
    );

    const a = at(positions, 'a');
    const b = at(positions, 'b');
    const c = at(positions, 'c');
    expect(a.y + NODE_HEIGHT).toBeLessThan(b.y);
    expect(b.y).toBe(c.y);
    expect(b.x + NODE_WIDTH).toBeLessThan(c.x);
    expect(Math.abs(a.x - (b.x + c.x) / 2)).toBeLessThanOrEqual(GRID / 2);
  });

  it('keeps a merge below the longest route, wrapping siblings and clearing tall titles', () => {
    const graph = body(
      ['start', 'merge', 'left', 'right'].map((id) => ({ id, type: 'condition' })),
      [
        { from: 'start', to: 'merge' },
        { from: 'start', to: 'left' },
        { from: 'start', to: 'right' },
        { from: 'left', to: 'merge' },
        { from: 'right', to: 'merge' },
      ],
      'start',
    );
    const heights = new Map([['left', 136]]);
    const wide = layoutBody(graph, heights, 900);
    const narrow = layoutBody(graph, heights, 300);
    expect(at(wide, 'left').y).toBe(at(wide, 'right').y);
    expect(at(wide, 'merge').y).toBeGreaterThanOrEqual(at(wide, 'left').y + 136 + ROW_GAP);
    expect(at(narrow, 'right').y).toBeGreaterThanOrEqual(at(narrow, 'left').y + 136 + ROW_GAP);
    expect(at(narrow, 'merge').y).toBeGreaterThan(at(narrow, 'right').y);
    expect(graph.nodes.map((n) => n.id)).toEqual(['start', 'merge', 'left', 'right']);
  });

  it('terminates on cycles and lays them in discovery order', () => {
    const positions = layoutBody(
      body(
        [
          { id: 'a', type: 'action' },
          { id: 'b', type: 'action' },
        ],
        [
          { from: 'a', to: 'b' },
          { from: 'b', to: 'a' },
        ],
        'a',
      ),
    );

    expect(Object.keys(positions).sort()).toEqual(['a', 'b']);
    expect(at(positions, 'a').y).toBeLessThan(at(positions, 'b').y);
  });

  it('wraps parallel paths as units so a child does not cross the next branch', () => {
    const graph = body(
      ['start', 'a', 'b', 'c', 'd'].map((id) => ({ id, type: 'action' })),
      [
        { from: 'start', to: 'a', when: 'first' },
        { from: 'start', to: 'b', when: 'second' },
        { from: 'a', to: 'c' },
        { from: 'b', to: 'd' },
      ],
      'start',
    );
    const narrow = layoutBody(graph, new Map(), 300);
    expect(Object.keys(narrow)).toEqual(['start', 'a', 'c', 'b', 'd']);
    expect(at(narrow, 'b').y - at(narrow, 'c').y).toBeGreaterThan(NODE_HEIGHT + ROW_GAP);
    const wide = layoutBody(graph);
    expect(at(wide, 'a').x).toBe(at(wide, 'c').x);
    expect(at(wide, 'b').x).toBe(at(wide, 'd').x);
    expect(at(wide, 'a').y).toBe(at(wide, 'b').y);
  });

  it('places orphans below reachable nodes', () => {
    const positions = layoutBody(orphanBody);

    expect(at(positions, 'orphan').y).toBeGreaterThan(at(positions, 'b').y);
    expect(at(positions, 'orphan').x).toBe(at(positions, 'a').x);
  });

  it('positions every node exactly once and snaps to the 8px grid', () => {
    const positions = layoutBody(orphanBody);

    expect(Object.keys(positions).sort()).toEqual(['a', 'b', 'orphan']);
    for (const point of Object.values(positions)) {
      expect(point.x % 8).toBe(0);
      expect(point.y % 8).toBe(0);
    }
  });

  it('falls back to the first node when start names no node', () => {
    const positions = layoutBody(
      body(
        [
          { id: 'a', type: 'action' },
          { id: 'b', type: 'set', values: {} },
        ],
        [{ from: 'a', to: 'b' }],
        'missing',
      ),
    );

    expect(at(positions, 'a').y).toBeLessThan(at(positions, 'b').y);
  });
});

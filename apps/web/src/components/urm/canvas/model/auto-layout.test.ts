import { describe, expect, it } from 'vitest';
import type { ProcessBody } from '@/api';
import { layoutBody } from './auto-layout';
import type { Point } from './types';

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

  it('advances layers left-to-right and spreads sibling branches vertically', () => {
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

    expect(at(positions, 'a').x).toBeLessThan(at(positions, 'b').x);
    expect(at(positions, 'b').x).toBe(at(positions, 'c').x);
    expect(at(positions, 'b').y).not.toBe(at(positions, 'c').y);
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
    expect(at(positions, 'a').x).toBeLessThan(at(positions, 'b').x);
  });

  it('places orphans in a trailing column after reachable nodes', () => {
    const positions = layoutBody(orphanBody);

    expect(at(positions, 'orphan').x).toBeGreaterThan(at(positions, 'b').x);
    expect(at(positions, 'orphan').y).toBe(at(positions, 'a').y);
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

    expect(at(positions, 'a').x).toBeLessThan(at(positions, 'b').x);
  });
});

import { describe, expect, it } from 'vitest';
import type { Point } from '../model/types';
import { findNodeInDirection } from './use-canvas-keyboard';

const positions: Record<string, Point> = {
  a: { x: 0, y: 0 },
  right: { x: 400, y: 0 },
  down: { x: 0, y: 200 },
  diagonal: { x: 400, y: 200 },
  left: { x: -400, y: 0 },
};

describe('findNodeInDirection', () => {
  it('prefers the straight neighbour over a diagonal one', () => {
    expect(findNodeInDirection(positions, 'a', 'ArrowRight')).toBe('right');
    expect(findNodeInDirection(positions, 'a', 'ArrowDown')).toBe('down');
    expect(findNodeInDirection(positions, 'a', 'ArrowLeft')).toBe('left');
  });

  it('falls back to the diagonal neighbour inside the cone', () => {
    expect(
      findNodeInDirection({ a: { x: 0, y: 0 }, diagonal: { x: 400, y: 200 } }, 'a', 'ArrowRight'),
    ).toBe('diagonal');
  });

  it('returns null when nothing lies in that direction', () => {
    expect(findNodeInDirection({ a: { x: 0, y: 0 } }, 'a', 'ArrowUp')).toBeNull();
  });
});

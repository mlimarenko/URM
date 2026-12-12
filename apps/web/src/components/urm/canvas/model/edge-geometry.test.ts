import { describe, expect, it } from 'vitest';
import {
  BACK_EDGE_LANE_OFFSET,
  SELF_LOOP_OFFSET,
  edgeGeometry,
  midpoint,
  portIn,
  portOut,
  roundedOrthogonalPath,
  terminalEdgeGeometry,
} from './edge-geometry';
import { NODE_HEIGHT, NODE_WIDTH } from './types';

describe('ports', () => {
  it('exits the right edge and enters the left edge, vertically centred', () => {
    const position = { x: 40, y: 80 };
    expect(portOut(position)).toEqual({ x: 40 + NODE_WIDTH, y: 80 + NODE_HEIGHT / 2 });
    expect(portIn(position)).toEqual({ x: 40, y: 80 + NODE_HEIGHT / 2 });
  });
});

describe('roundedOrthogonalPath', () => {
  it('drops duplicate points and emits a single move for one point', () => {
    expect(roundedOrthogonalPath([{ x: 5, y: 5 }])).toBe('M 5 5');
    expect(
      roundedOrthogonalPath([
        { x: 0, y: 0 },
        { x: 0, y: 0 },
        { x: 10, y: 0 },
      ]),
    ).toBe('M 0 0 L 10 0');
  });

  it('rounds a real corner with a quadratic segment', () => {
    const path = roundedOrthogonalPath([
      { x: 0, y: 0 },
      { x: 100, y: 0 },
      { x: 100, y: 100 },
    ]);
    expect(path.startsWith('M 0 0')).toBe(true);
    expect(path).toContain('Q');
  });
});

describe('midpoint', () => {
  it('returns the middle of the longest segment', () => {
    expect(
      midpoint([
        { x: 0, y: 0 },
        { x: 0, y: 10 },
        { x: 100, y: 10 },
      ]),
    ).toEqual({ x: 50, y: 10 });
  });
});

describe('edgeGeometry', () => {
  it('routes terminal branches outside source/target cards and the normal horizontal hit path', () => {
    const source = { x: 16, y: 16 };
    const target = { x: 312, y: 16 };
    const normal = edgeGeometry(source, target);
    const terminal = terminalEdgeGeometry(source, 0, [source, target], [normal]);
    if (!terminal) throw new Error('Expected a free terminal exit');
    expect(terminal.path).not.toBe(normal.path);
    expect(terminal.from.y - 6).toBeGreaterThan(source.y + NODE_HEIGHT);
    expect(terminal.to.x).toBeLessThan(source.x + NODE_WIDTH);
    expect(terminal.to.x).toBeLessThan(target.x - 6);
    expect(terminal.from.y - 6).toBeGreaterThan(normal.from.y + 6);
    const second = terminalEdgeGeometry(source, 1, [source, target], [normal, terminal]);
    if (!second) throw new Error('Expected another terminal exit');
    expect(second.path).not.toBe(terminal.path);
    // Adjacent terminal hit areas stay separate, not just distinct SVG strings.
    expect(
      Math.abs(second.from.x - terminal.from.x) >= 14 || second.from.y !== terminal.from.y,
    ).toBe(true);
  });
  it('uses an unobstructed source-local exit when a card occupies the first terminal lane', () => {
    const source = { x: 0, y: 0 };
    const blocker = { x: 0, y: 80 };
    const terminal = terminalEdgeGeometry(source, 0, [source, blocker], []);
    if (!terminal) throw new Error('Expected free upper exit');
    expect(terminal.from.y).toBeLessThan(source.y);
    expect(terminal.to.y).toBeLessThan(source.y);
  });
  it('routes a forward edge between the ports without a side lane', () => {
    const geometry = edgeGeometry({ x: 0, y: 0 }, { x: 400, y: 200 });

    expect(geometry.isBackEdge).toBe(false);
    expect(geometry.isSelfLoop).toBe(false);
    expect(geometry.from).toEqual(portOut({ x: 0, y: 0 }));
    expect(geometry.to).toEqual(portIn({ x: 400, y: 200 }));
    expect(geometry.path.startsWith('M ')).toBe(true);
    expect(geometry.label.y).toBeGreaterThan(0);
  });

  it('routes a back edge through a lane below both nodes', () => {
    const source = { x: 400, y: 0 };
    const target = { x: 0, y: 0 };
    const geometry = edgeGeometry(source, target);

    expect(geometry.isBackEdge).toBe(true);
    expect(geometry.label.y).toBeGreaterThan(portOut(source).y + BACK_EDGE_LANE_OFFSET - 1);
  });

  it('routes a self-loop around the node', () => {
    const node = { x: 100, y: 100 };
    const geometry = edgeGeometry(node, node, { selfLoop: true });

    expect(geometry.isSelfLoop).toBe(true);
    expect(geometry.isBackEdge).toBe(false);
    expect(geometry.from).toEqual(portOut(node));
    expect(geometry.to).toEqual(portIn(node));
    expect(geometry.label.y).toBe(node.y - SELF_LOOP_OFFSET);
  });
});

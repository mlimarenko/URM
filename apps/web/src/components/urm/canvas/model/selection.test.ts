import { describe, expect, it } from 'vitest';
import type { ProcessBody } from '@/api';
import {
  clearSelection,
  deleteSelection,
  isNodeSelected,
  nodesInRect,
  selectEdge,
  selectNode,
  toggleEdge,
  toggleNode,
} from './selection';
import { NODE_HEIGHT, NODE_WIDTH, emptySelection } from './types';

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action' },
    { id: 'b', type: 'action' },
    { id: 'c', type: 'set', values: {} },
  ],
  edges: [
    { from: 'a', to: 'b' },
    { from: 'b', to: 'c' },
    { from: 'a', to: 'c', when: 'skip' },
  ],
};

describe('selection toggles', () => {
  it('selects one node and clears edges', () => {
    expect(selectNode({ nodeIds: ['x'], edgeIndexes: [3] }, 'a')).toEqual({
      nodeIds: ['a'],
      edgeIndexes: [],
    });
  });

  it('toggles membership without duplicates', () => {
    const selected = toggleNode(emptySelection(), 'a');
    expect(selected.nodeIds).toEqual(['a']);
    expect(isNodeSelected(selected, 'a')).toBe(true);
    expect(toggleNode(selected, 'a').nodeIds).toEqual([]);
    expect(toggleNode(selected, 'b').nodeIds).toEqual(['a', 'b']);
  });

  it('selects an edge and clears', () => {
    expect(selectEdge(emptySelection(), 2)).toEqual({ nodeIds: [], edgeIndexes: [2] });
    expect(toggleEdge(selectEdge(emptySelection(), 2), 2).edgeIndexes).toEqual([]);
    expect(clearSelection()).toEqual({ nodeIds: [], edgeIndexes: [] });
  });
});

describe('deleteSelection', () => {
  it('removes selected nodes and every attached edge, keeping the rest', () => {
    const result = deleteSelection(body, { nodeIds: ['b'], edgeIndexes: [] });

    expect(result.nodes.map((node) => node.id)).toEqual(['a', 'c']);
    expect(result.edges).toEqual([{ from: 'a', to: 'c', when: 'skip' }]);
    expect(result.start).toBe('a');
  });

  it('removes a selected edge by index only', () => {
    const result = deleteSelection(body, { nodeIds: [], edgeIndexes: [1] });

    expect(result.edges).toEqual([
      { from: 'a', to: 'b' },
      { from: 'a', to: 'c', when: 'skip' },
    ]);
  });

  it('reassigns start to the first remaining node when start is deleted', () => {
    const result = deleteSelection(body, { nodeIds: ['a'], edgeIndexes: [] });

    expect(result.nodes.map((node) => node.id)).toEqual(['b', 'c']);
    expect(result.start).toBe('b');
  });

  it('returns the same body when nothing is selected', () => {
    expect(deleteSelection(body, emptySelection())).toBe(body);
  });
});

describe('nodesInRect', () => {
  const positions = {
    a: { x: 0, y: 0, width: NODE_WIDTH, height: 98 },
    b: { x: 400, y: 0, width: NODE_WIDTH, height: NODE_HEIGHT },
    c: { x: 0, y: 200, width: NODE_WIDTH, height: NODE_HEIGHT },
  };

  it('hits nodes that overlap the rectangle, with a tolerance of the node box', () => {
    expect(nodesInRect(positions, { x: 0, y: 90, width: 800, height: 5 })).toEqual(['a']);
    expect(
      nodesInRect(positions, { x: -10, y: -10, width: NODE_WIDTH, height: NODE_HEIGHT }),
    ).toEqual(['a']);
    expect(nodesInRect(positions, { x: 0, y: 0, width: 1000, height: 1000 })).toEqual([
      'a',
      'b',
      'c',
    ]);
    expect(nodesInRect(positions, { x: 500, y: 500, width: 10, height: 10 })).toEqual([]);
  });

  it('normalises a reversed marquee rectangle', () => {
    expect(
      nodesInRect(positions, {
        x: NODE_WIDTH,
        y: NODE_HEIGHT,
        width: -NODE_WIDTH,
        height: -NODE_HEIGHT,
      }),
    ).toEqual(['a']);
  });
});

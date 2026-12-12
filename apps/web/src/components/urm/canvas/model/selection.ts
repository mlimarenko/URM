import type { ProcessBody } from '@/api';
import {
  NODE_HEIGHT,
  NODE_WIDTH,
  emptySelection,
  type Point,
  type Rect,
  type Selection,
} from './types';

/** Replace the selection with one node. */
export function selectNode(_selection: Selection, id: string): Selection {
  return { nodeIds: [id], edgeIndexes: [] };
}

/** Add a node to the selection, or remove it when already present. */
export function toggleNode(selection: Selection, id: string): Selection {
  const nodeIds = selection.nodeIds.includes(id)
    ? selection.nodeIds.filter((candidate) => candidate !== id)
    : [...selection.nodeIds, id];
  return { nodeIds, edgeIndexes: selection.edgeIndexes };
}

export function isNodeSelected(selection: Selection, id: string): boolean {
  return selection.nodeIds.includes(id);
}

/** Replace the selection with one edge position. */
export function selectEdge(_selection: Selection, index: number): Selection {
  return { nodeIds: [], edgeIndexes: [index] };
}

/** Add an edge position to the selection, or remove it when already present. */
export function toggleEdge(selection: Selection, index: number): Selection {
  const edgeIndexes = selection.edgeIndexes.includes(index)
    ? selection.edgeIndexes.filter((candidate) => candidate !== index)
    : [...selection.edgeIndexes, index];
  return { nodeIds: selection.nodeIds, edgeIndexes };
}

export function clearSelection(): Selection {
  return emptySelection();
}

/**
 * Remove the selected nodes and edges from a body. Edges attached to a removed
 * node go with it; node and edge declaration order is otherwise preserved. If
 * the start node is removed, the first remaining node becomes the start.
 */
export function deleteSelection(body: ProcessBody, selection: Selection): ProcessBody {
  if (selection.nodeIds.length === 0 && selection.edgeIndexes.length === 0) return body;

  const removedNodes = new Set(selection.nodeIds);
  const removedEdges = new Set(selection.edgeIndexes);
  const nodes = body.nodes.filter((node) => !removedNodes.has(node.id));
  const edges = body.edges.filter(
    (edge, index) =>
      !removedEdges.has(index) &&
      !removedNodes.has(edge.from) &&
      (edge.to === null || !removedNodes.has(edge.to)),
  );
  const start = removedNodes.has(body.start) ? (nodes[0]?.id ?? '') : body.start;

  return { ...body, start, nodes, edges };
}

/**
 * Node ids whose box intersects the marquee rectangle. A reversed marquee
 * (negative width/height) is normalised first.
 */
export function nodesInRect(positions: Readonly<Record<string, Point>>, rect: Rect): string[] {
  const left = Math.min(rect.x, rect.x + rect.width);
  const right = Math.max(rect.x, rect.x + rect.width);
  const top = Math.min(rect.y, rect.y + rect.height);
  const bottom = Math.max(rect.y, rect.y + rect.height);

  return Object.entries(positions)
    .filter(
      ([, point]) =>
        point.x <= right &&
        point.x + NODE_WIDTH >= left &&
        point.y <= bottom &&
        point.y + NODE_HEIGHT >= top,
    )
    .map(([id]) => id);
}

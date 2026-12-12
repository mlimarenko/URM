import type { ProcessBody } from '@/api';
import { layoutBody } from './auto-layout';
import type { CanvasDoc, Point } from './types';

/**
 * Build the canvas document: positions come from `node.ui` when the body
 * carries one, and from the layered layout otherwise.
 */
export function bodyToDoc(body: ProcessBody): CanvasDoc {
  const fallback = layoutBody(body);
  const positions: Record<string, Point> = {};
  for (const node of body.nodes) {
    const ui = node.ui;
    positions[node.id] = ui ? { x: ui.x, y: ui.y } : (fallback[node.id] ?? { x: 0, y: 0 });
  }
  return { body, positions };
}

/**
 * Serialize the canvas back to a body. Node order and every non-position key
 * are preserved; `ui` is written rounded to whole pixels. Edges are untouched.
 */
export function docToBody(doc: CanvasDoc): ProcessBody {
  return {
    ...doc.body,
    nodes: doc.body.nodes.map((node) => {
      const point = doc.positions[node.id];
      if (!point) return node;
      return { ...node, ui: { x: Math.round(point.x), y: Math.round(point.y) } };
    }),
  };
}

import type { ProcessBody } from '@/api';
import { layoutBody } from './auto-layout';
import type { CanvasDoc } from './types';

/** Display is always a projection of the current graph and viewport. */
export function displayPositions(
  doc: CanvasDoc,
  heights: ReadonlyMap<string, number>,
  available: number,
) {
  return layoutBody(doc.body, heights, available);
}

/** Wrap the persisted body without modifying it. */
export function bodyToDoc(body: ProcessBody): CanvasDoc {
  return { body };
}

/** Serialization preserves the original graph, including any stored UI metadata. */
export function docToBody(doc: CanvasDoc): ProcessBody {
  return doc.body;
}

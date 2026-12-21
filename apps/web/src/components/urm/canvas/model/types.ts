import type { ProcessBody, ProcessNode } from '@/api';

/**
 * Canvas model shared types. The body is the execution contract: `nodes` order
 * is presentation order and is never reordered by layout. Positions are a
 * projection beside the body and never change `ProcessBody`.
 */

export type { ProcessEdge } from '@/api/types';

/** Node kind from the API node union. */
export type ProcessNodeType = ProcessNode['type'];

export interface Point {
  x: number;
  y: number;
}

/** Axis-aligned rectangle; `width`/`height` may be negative while dragging. */
export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface Viewport {
  x: number;
  y: number;
  zoom: number;
}

/** Selected node ids and selected edge positions in `body.edges`. */
export interface Selection {
  nodeIds: string[];
  edgeIndexes: number[];
}

/** The persisted execution contract. */
export interface CanvasDoc {
  body: ProcessBody;
}

/** Direction of a block reorder in `body.nodes`. */
export type ReorderDirection = 'up' | 'down';

/** Drag/position snap step. */
export const GRID = 8;

export const NODE_WIDTH = 224;
export const NODE_HEIGHT = 52;

/** Distance from the canvas origin to the first node column/row. */
export const CANVAS_PADDING = GRID * 2;

export const COLUMN_GAP = 32;
export const ROW_GAP = 40;

export function emptySelection(): Selection {
  return { nodeIds: [], edgeIndexes: [] };
}

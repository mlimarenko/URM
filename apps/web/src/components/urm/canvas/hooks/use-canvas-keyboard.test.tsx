import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { initialEditorState } from '../model/editor-state';
import type { Point } from '../model/types';
import { findNodeInDirection, useCanvasKeyboard } from './use-canvas-keyboard';
import type { CanvasViewportApi } from './use-canvas-viewport';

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

it('navigates with arrows and does not intercept modified arrows or move nodes', () => {
  const state = initialEditorState({
    schema_version: 1,
    start: 'a',
    nodes: [
      { id: 'a', type: 'set' },
      { id: 'right', type: 'set' },
    ],
    edges: [],
  });
  const dispatch = vi.fn();
  const onNavigateNode = vi.fn();
  const { result } = renderHook(() =>
    useCanvasKeyboard({
      state,
      positions,
      dispatch,
      onNavigateNode,
      onFit: vi.fn(),
      viewport: {} as CanvasViewportApi,
    }),
  );
  const modified = new KeyboardEvent('keydown', {
    key: 'ArrowRight',
    ctrlKey: true,
    cancelable: true,
  });
  act(() => {
    result.current.onKeyDown(modified);
  });
  expect(modified.defaultPrevented).toBe(false);
  expect(dispatch).not.toHaveBeenCalled();
  act(() => {
    result.current.onKeyDown(new KeyboardEvent('keydown', { key: 'ArrowRight' }));
  });
  expect(onNavigateNode).toHaveBeenCalledWith('right');
});

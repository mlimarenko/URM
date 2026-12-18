import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, renderHook, screen } from '@testing-library/react';
import {
  contentBounds,
  FIT_PADDING,
  MIN_READABLE_ZOOM,
  useCanvasViewport,
} from './use-canvas-viewport';
import { NODE_HEIGHT, NODE_WIDTH } from '../model/types';

/** The hook measures its container; jsdom returns zeros unless the box is stubbed. */
function stubRect(
  element: HTMLElement,
  left: number,
  top: number,
  width = 800,
  height = 600,
): void {
  element.getBoundingClientRect = () => ({
    x: left,
    y: top,
    left,
    top,
    right: left + width,
    bottom: top + height,
    width,
    height,
    toJSON: () => ({}),
  });
}

function Harness() {
  const { viewport, containerRef, zoomBy } = useCanvasViewport({ x: 0, y: 0, zoom: 1 });
  return (
    <>
      <div ref={containerRef} data-testid="viewport-host" />
      <output data-testid="viewport">
        {`${String(viewport.x)},${String(viewport.y)},${String(viewport.zoom)}`}
      </output>
      <button
        type="button"
        onClick={() => {
          zoomBy(2);
        }}
      >
        zoom
      </button>
    </>
  );
}

beforeEach(() => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe(): void {
        /* jsdom stub: the hook keeps its fixed fallback box. */
      }
      unobserve(): void {
        /* jsdom stub */
      }
      disconnect(): void {
        /* jsdom stub */
      }
    },
  );
});

describe('useCanvasViewport.zoomBy', () => {
  it('keeps the container centre fixed even when the container sits at a DOM offset', () => {
    render(<Harness />);
    stubRect(screen.getByTestId('viewport-host'), 100, 50);

    fireEvent.click(screen.getByRole('button', { name: 'zoom' }));

    // Fallback box 800×600 → local centre (400, 300); graph point (400, 300)
    // under it must stay put: x = 400 − 400·2, y = 300 − 300·2.
    expect(screen.getByTestId('viewport').textContent).toBe('-400,-300,2');
  });
});

describe('readable initial framing', () => {
  const start = { x: 50, y: -20, width: NODE_WIDTH, height: NODE_HEIGHT };
  const end = { ...start, x: 2200, y: 240 };
  const bounds = contentBounds({ start, end });

  it('keeps a long graph readable and opens at its start without an empty lead-in', () => {
    const { result } = renderHook(() => useCanvasViewport({ x: 0, y: 0, zoom: 1 }));
    act(() => {
      result.current.fitToContent(bounds, start);
    });
    const { viewport } = result.current;
    expect(viewport.zoom).toBeGreaterThanOrEqual(MIN_READABLE_ZOOM);
    expect(viewport.x + (start.x + NODE_WIDTH / 2) * viewport.zoom).toBeCloseTo(400);
    expect(viewport.y + start.y * viewport.zoom).toBeGreaterThanOrEqual(FIT_PADDING);
  });

  it('still fits the entire graph when the user explicitly requests an overview', () => {
    const { result } = renderHook(() => useCanvasViewport({ x: 0, y: 0, zoom: 1 }));
    act(() => {
      result.current.fitToContent(bounds);
    });
    const { viewport } = result.current;
    expect(viewport.zoom).toBeLessThan(0.75);
    expect(viewport.x + start.x * viewport.zoom).toBeCloseTo(FIT_PADDING);
    expect(viewport.x + (end.x + NODE_WIDTH) * viewport.zoom).toBeCloseTo(800 - FIT_PADDING);
  });
});

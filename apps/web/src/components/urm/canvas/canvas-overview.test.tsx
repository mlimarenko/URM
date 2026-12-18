import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import { CanvasOverview } from './canvas-overview';
import { NODE_HEIGHT, NODE_WIDTH } from './model/types';

const card = { x: 0, y: 0, width: NODE_WIDTH, height: NODE_HEIGHT };

/** Renders the point-and-viewport double at the fixed 800×600 overview size. */
function renderOverview(onCenter = vi.fn()) {
  render(
    <CanvasOverview
      boxes={{ a: card }}
      viewport={{ x: 0, y: 0, zoom: 1 }}
      size={{ width: 800, height: 600 }}
      onCenter={onCenter}
    />,
  );
  return { onCenter, overlay: screen.getByTestId('canvas-overview') };
}

describe('CanvasOverview', () => {
  it('draws every node and the viewport rectangle', () => {
    render(
      <CanvasOverview
        boxes={{ a: card, b: { ...card, x: 400 } }}
        viewport={{ x: 0, y: 0, zoom: 1 }}
        size={{ width: 800, height: 600 }}
        onCenter={vi.fn()}
      />,
    );

    expect(screen.getByTestId('overview-node-a')).toBeInTheDocument();
    expect(screen.getByTestId('overview-node-b')).toBeInTheDocument();
    expect(screen.getByTestId('canvas-overview-viewport')).toBeInTheDocument();
  });

  it('centres the viewport on the clicked graph point', () => {
    const { onCenter, overlay } = renderOverview();
    overlay.getBoundingClientRect = () => ({
      x: 0,
      y: 0,
      left: 0,
      top: 0,
      right: 168,
      bottom: 112,
      width: 168,
      height: 112,
      toJSON: () => ({}),
    });

    fireEvent.pointerDown(overlay, { clientX: 88, clientY: 60 });

    expect(onCenter).toHaveBeenCalledTimes(1);
    const point = onCenter.mock.calls[0]?.[0] as { x: number; y: number } | undefined;
    expect(point).toBeDefined();
    expect(point?.x).toBeGreaterThan(90);
    expect(point?.x).toBeLessThan(130);
  });

  it('ignores another pointer and stops its own drag when the window loses focus', () => {
    const { onCenter, overlay } = renderOverview();
    fireEvent.pointerDown(overlay, { pointerId: 1, clientX: 80, clientY: 60 });
    fireEvent.pointerDown(overlay, { pointerId: 2, clientX: 100, clientY: 80 });
    fireEvent.pointerMove(window, { pointerId: 2, clientX: 120, clientY: 80 });
    fireEvent.pointerUp(window, { pointerId: 2 });
    expect(onCenter).toHaveBeenCalledTimes(1);
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 90, clientY: 60 });
    expect(onCenter).toHaveBeenCalledTimes(2);
    fireEvent(window, new Event('blur'));
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 100, clientY: 60 });
    expect(onCenter).toHaveBeenCalledTimes(2);
  });
});

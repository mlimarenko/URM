import { memo, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from 'react';
import { NODE_HEIGHT, NODE_WIDTH, type Point, type Selection, type Viewport } from './model/types';
import { contentBounds, type CanvasSize } from './hooks/use-canvas-viewport';
import { useWindowPointerDrag } from './hooks/use-window-pointer-drag';

const MAP_WIDTH = 168;
const MAP_HEIGHT = 112;
const MAP_PADDING = 8;

export interface CanvasOverviewProps {
  positions: Readonly<Record<string, Point>>;
  viewport: Viewport;
  size: CanvasSize;
  selection?: Selection | undefined;
  onCenter: (point: Point) => void;
}

/**
 * Minimap (bottom-right): every node as a small box plus the current viewport
 * rectangle. Click or drag inside moves the viewport to that graph point.
 */
export const CanvasOverview = memo(function CanvasOverview({
  positions,
  viewport,
  size,
  selection,
  onCenter,
}: CanvasOverviewProps) {
  const overlayRef = useRef<HTMLDivElement | null>(null);
  const [pointerId, setPointerId] = useState<number | null>(null);
  const activePointer = useRef<number | null>(null);
  const content = useMemo(() => contentBounds(positions), [positions]);
  const selected = useMemo(() => new Set(selection?.nodeIds ?? []), [selection]);

  const scale = content
    ? Math.min(
        (MAP_WIDTH - MAP_PADDING * 2) / Math.max(content.width, 1),
        (MAP_HEIGHT - MAP_PADDING * 2) / Math.max(content.height, 1),
      )
    : 1;
  // Содержимое карты — по центру, а не в верхнем левом углу.
  const offsetX = content ? (MAP_WIDTH - content.width * scale) / 2 - content.x * scale : 0;
  const offsetY = content ? (MAP_HEIGHT - content.height * scale) / 2 - content.y * scale : 0;

  const toMap = (point: Point): Point => ({
    x: point.x * scale + offsetX,
    y: point.y * scale + offsetY,
  });

  // Рамка обзора обрезается по карте: при большом отдалении она шире содержимого.
  const viewBox = (() => {
    if (!(size.width > 0 && size.height > 0)) return null;
    const topLeft = toMap({ x: -viewport.x / viewport.zoom, y: -viewport.y / viewport.zoom });
    const width = (size.width / viewport.zoom) * scale;
    const height = (size.height / viewport.zoom) * scale;
    const left = Math.max(0, Math.min(topLeft.x, MAP_WIDTH));
    const top = Math.max(0, Math.min(topLeft.y, MAP_HEIGHT));
    return {
      left,
      top,
      width: Math.max(0, Math.min(topLeft.x + width, MAP_WIDTH) - left),
      height: Math.max(0, Math.min(topLeft.y + height, MAP_HEIGHT) - top),
    };
  })();

  const moveTo = (clientX: number, clientY: number): void => {
    const rect = overlayRef.current?.getBoundingClientRect();
    if (!rect) return;
    const graphX = (clientX - rect.left - offsetX) / scale;
    const graphY = (clientY - rect.top - offsetY) / scale;
    onCenter({ x: graphX, y: graphY });
  };

  const onPointerDown = (event: ReactPointerEvent<HTMLDivElement>): void => {
    event.stopPropagation();
    if (event.button !== 0 || activePointer.current !== null) return;
    activePointer.current = event.pointerId;
    setPointerId(event.pointerId);
    if (typeof event.currentTarget.setPointerCapture === 'function') {
      event.currentTarget.setPointerCapture(event.pointerId);
    }
    moveTo(event.clientX, event.clientY);
  };
  useWindowPointerDrag(
    pointerId,
    (event) => {
      moveTo(event.clientX, event.clientY);
    },
    () => {
      const element = overlayRef.current;
      const current = activePointer.current;
      if (element && current !== null && element.hasPointerCapture(current)) {
        element.releasePointerCapture(current);
      }
      activePointer.current = null;
      setPointerId(null);
    },
  );

  if (!content) return null;

  return (
    <div
      ref={overlayRef}
      data-testid="canvas-overview"
      className="pointer-events-auto absolute bottom-3 right-3 overflow-hidden rounded-lg border border-border bg-card/90 shadow-sm"
      style={{ width: MAP_WIDTH, height: MAP_HEIGHT }}
      onPointerDown={onPointerDown}
    >
      {Object.entries(positions).map(([id, point]) => {
        const mapped = toMap(point);
        return (
          <span
            key={id}
            data-testid={`overview-node-${id}`}
            className={
              selected.has(id)
                ? 'absolute rounded-[2px] bg-primary'
                : 'absolute rounded-[2px] bg-muted-foreground/40'
            }
            style={{
              left: mapped.x,
              top: mapped.y,
              width: Math.max(3, NODE_WIDTH * scale),
              height: Math.max(2, NODE_HEIGHT * scale),
            }}
          />
        );
      })}
      {viewBox && viewBox.width > 0 && viewBox.height > 0 ? (
        <span
          data-testid="canvas-overview-viewport"
          className="pointer-events-none absolute border border-primary bg-primary/5"
          style={viewBox}
        />
      ) : null}
    </div>
  );
});

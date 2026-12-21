import { memo, useId, useMemo, useRef, useState, type DragEvent } from 'react';
import type { ProcessBody } from '@/api';
import { cn } from '@/lib/utils';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { roundedOrthogonalPath, type EdgeGeometry } from './model/edge-geometry';
import { nodeDisplayLabel } from './model/node-label';
import type { Point, Rect, Selection } from './model/types';

interface PendingEdge {
  from: Point;
  to: Point;
}

export interface EdgeLayerProps {
  body: ProcessBody;
  routes: readonly (EdgeGeometry | null)[];
  selection: Selection;
  pending: PendingEdge | null;
  readOnly?: boolean | undefined;
  /** Canvas zoom keeps the invisible edge hit stroke usable at low zoom. */
  zoom?: number | undefined;
  /** Explicit canvas-space hit width; overrides the zoom-derived width. */
  hitStrokeWidth?: number | undefined;
  onSelectEdge: (index: number) => void;
  onSetWhen: (index: number, when: string | undefined) => void;
  onDropBlockOnEdge?: ((event: DragEvent<SVGPathElement>, index: number) => void) | undefined;
}

interface EdgeLabelProps {
  index: number;
  bounds: Rect;
  when: string | undefined;
  terminal: boolean;
  selected: boolean;
  readOnly: boolean;
  onSelect: () => void;
  onCommit: (when: string | undefined) => void;
}

/** Keep the differing end of long predicates visible. Only the preview is shortened. */
function caption(when: string, width: number): string {
  const chars = Array.from(when);
  const limit = Math.max(3, Math.floor((width - 12) / 7.5));
  if (chars.length <= limit) return when;
  const end = chars.slice(1 - limit).join('');
  const boundary = end.search(/[.\s]/u);
  return boundary >= 0 && boundary < Math.min(10, end.length / 2)
    ? `… ${end.slice(boundary + 1)}`
    : `…${end}`;
}

function EdgeLabel({
  index,
  bounds,
  when,
  terminal,
  selected,
  readOnly,
  onSelect,
  onCommit,
}: Readonly<EdgeLabelProps>) {
  const t = useText();
  const [editing, setEditing] = useState(false);
  const restoreFocus = useRef(false);
  const finish = terminal ? t('canvasNodeFinish') : '';
  const text = [when, finish].filter(Boolean).join(' · ');
  const edit = editing && !readOnly;
  const width = edit ? 192 : bounds.width;
  return (
    <foreignObject
      x={bounds.x + (bounds.width - width) / 2}
      y={bounds.y}
      width={width}
      height={bounds.height}
      className="pointer-events-auto overflow-visible"
    >
      {edit ? (
        <input
          ref={(el) => {
            el?.focus({ preventScroll: true });
          }}
          data-testid="edge-when-input"
          aria-label={t('canvasEditWhen')}
          defaultValue={when}
          onKeyDown={(event) => {
            if (event.key !== 'Enter' && event.key !== 'Escape') return;
            event.preventDefault();
            restoreFocus.current = true;
            if (event.key === 'Escape') event.currentTarget.value = when ?? '';
            event.currentTarget.blur();
          }}
          onBlur={(event) => {
            const value = event.currentTarget.value;
            if (value !== when) onCommit(value.trim() || undefined);
            setEditing(false);
          }}
          className="h-full w-full rounded-md border border-primary bg-card px-1.5 text-xs text-foreground outline-2 outline-ring"
        />
      ) : (
        <button
          ref={(el) => {
            if (el && restoreFocus.current) {
              restoreFocus.current = false;
              el.focus({ preventScroll: true });
            }
          }}
          type="button"
          title={text}
          aria-label={text}
          data-testid={`canvas-edge-label-${String(index)}`}
          className={cn(
            'flex size-full cursor-pointer select-none flex-col items-center justify-center rounded-md border bg-card px-1.5 text-[12px] leading-4 text-foreground hover:bg-accent focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring',
            selected ? 'border-primary font-semibold' : 'border-muted-foreground/80',
          )}
          onClick={() => {
            if (!readOnly && when) setEditing(true);
            else onSelect();
          }}
        >
          {when && <span className="max-w-full truncate">{caption(when, width)}</span>}
          {terminal && (
            <span
              data-testid={`canvas-edge-finish-${String(index)}`}
              className="font-medium text-ok"
            >
              {finish}
            </span>
          )}
        </button>
      )}
    </foreignObject>
  );
}

/**
 * Single SVG edge layer: rounded orthogonal paths, arrow markers, `when` label
 * chips with inline editing, selection highlight, back-edge side lanes and the
 * pending connection line. Node cards render above this layer.
 */
export const EdgeLayer = memo(function EdgeLayer({
  body,
  routes,
  selection,
  pending,
  readOnly = false,
  zoom = 1,
  hitStrokeWidth,
  onSelectEdge,
  onSetWhen,
  onDropBlockOnEdge,
}: EdgeLayerProps) {
  const arrow = useId();
  const t = useText();
  const { language } = useLanguage();
  const nodesById = useMemo(() => new Map(body.nodes.map((node) => [node.id, node])), [body.nodes]);
  const labelOf = (id: string): string => {
    const node = nodesById.get(id);
    return node ? nodeDisplayLabel(node, language) : id;
  };
  // Keep the hit stroke about 12 screen pixels wide at any zoom, capped so a
  // very shrunk overview does not turn the whole graph into one hit target.
  const hitWidth = hitStrokeWidth ?? Math.min(80, Math.max(12, 12 / Math.max(zoom, 0.04)));
  const hasFocus = selection.nodeIds.length > 0 || selection.edgeIndexes.length > 0;

  return (
    <svg
      className="pointer-events-none absolute left-0 top-0 overflow-visible"
      style={{ width: 1, height: 1 }}
    >
      <defs>
        <marker
          id={arrow}
          viewBox="0 0 10 10"
          refX="14"
          refY="5"
          markerUnits="userSpaceOnUse"
          markerWidth="10"
          markerHeight="10"
          orient="auto-start-reverse"
          className="fill-muted-foreground"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" />
        </marker>
        <marker
          id={`${arrow}-selected`}
          viewBox="0 0 10 10"
          refX="14"
          refY="5"
          markerUnits="userSpaceOnUse"
          markerWidth="10"
          markerHeight="10"
          orient="auto-start-reverse"
          className="fill-primary"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" />
        </marker>
      </defs>

      {body.edges.map((edge, index) => {
        const geometry = routes[index];
        if (!geometry) return null;
        const edgeSelected = selection.edgeIndexes.includes(index);
        const selected =
          edgeSelected ||
          selection.nodeIds.includes(edge.from) ||
          (edge.to !== null && selection.nodeIds.includes(edge.to));
        const targetLabel = edge.to === null ? t('canvasNodeFinish') : labelOf(edge.to);
        const edgeName = [
          t('canvasEdgeDiagnostic', { row: index + 1 }),
          `${labelOf(edge.from)} → ${targetLabel}`,
          edge.when ? `${t('canvasEditWhen')}: ${edge.when}` : '',
        ]
          .filter(Boolean)
          .join(', ');
        return (
          <g
            key={`${edge.from}->${edge.to ?? 'null'}:${String(index)}`}
            className={cn('group', hasFocus && !selected && 'opacity-35')}
          >
            {/* Невидимая широкая полоса под линией: тонкое ребро иначе
                попадает под курсор только точным попаданием в 1.5 px. */}
            <path
              data-testid={`canvas-edge-hit-${String(index)}`}
              d={geometry.path}
              fill="none"
              stroke="transparent"
              strokeWidth={hitWidth}
              strokeLinecap="round"
              strokeLinejoin="round"
              role="button"
              tabIndex={0}
              aria-label={edgeName}
              aria-pressed={edgeSelected}
              className="cursor-pointer rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
              style={{ pointerEvents: 'stroke' }}
              onPointerDown={(event) => {
                if (event.button !== 0) return;
                event.stopPropagation();
                event.preventDefault();
                onSelectEdge(index);
              }}
              onClick={(event) => {
                // Mouse and touch selection happens on pointerdown; this is the
                // assistive-technology click path for the focusable SVG target.
                if (event.detail !== 0) return;
                event.stopPropagation();
                onSelectEdge(index);
              }}
              onKeyDown={(event) => {
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                event.stopPropagation();
                onSelectEdge(index);
              }}
              onDragOver={(event) => {
                if (readOnly || !onDropBlockOnEdge) return;
                event.preventDefault();
                event.stopPropagation();
                event.dataTransfer.dropEffect = 'copy';
              }}
              onDrop={(event) => {
                if (readOnly || !onDropBlockOnEdge) return;
                onDropBlockOnEdge(event, index);
              }}
            />
            <path
              data-testid={`canvas-edge-${String(index)}`}
              d={geometry.path}
              fill="none"
              strokeWidth={selected ? 2.5 : 1.75}
              strokeDasharray={geometry.isBackEdge || geometry.isSelfLoop ? '6 4' : undefined}
              className={cn(
                selected ? 'stroke-primary' : 'stroke-muted-foreground',
                'group-focus-within:stroke-primary',
              )}
              markerEnd={`url(#${arrow}${selected ? '-selected' : ''})`}
            />
          </g>
        );
      })}
      {body.edges.map((edge, index) => {
        const bounds = routes[index]?.labelBounds;
        if (!bounds) return null;
        return (
          <EdgeLabel
            key={`${edge.from}:${String(index)}:${edge.to ?? ''}`}
            index={index}
            bounds={bounds}
            terminal={edge.to === null}
            when={edge.when}
            selected={selection.edgeIndexes.includes(index)}
            readOnly={readOnly}
            onSelect={() => {
              onSelectEdge(index);
            }}
            onCommit={(when) => {
              onSetWhen(index, when);
            }}
          />
        );
      })}

      {pending ? (
        <path
          data-testid="canvas-pending-edge"
          d={roundedOrthogonalPath([
            pending.from,
            { x: pending.from.x, y: (pending.from.y + pending.to.y) / 2 },
            { x: pending.to.x, y: (pending.from.y + pending.to.y) / 2 },
            pending.to,
          ])}
          fill="none"
          strokeWidth={2}
          strokeDasharray="4 4"
          className="stroke-primary"
        />
      ) : null}
    </svg>
  );
});

import { memo, useEffect, useRef, useState } from 'react';
import type { ProcessBody } from '@/api';
import { cn } from '@/lib/utils';
import { useText } from '@/i18n/messages';
import {
  edgeGeometry,
  roundedOrthogonalPath,
  terminalEdgeGeometry,
  type EdgeGeometry,
} from './model/edge-geometry';
import type { Point, Selection } from './model/types';

interface PendingEdge {
  from: Point;
  to: Point;
}

export interface EdgeLayerProps {
  body: ProcessBody;
  positions: Readonly<Record<string, Point>>;
  selection: Selection;
  pending: PendingEdge | null;
  readOnly?: boolean | undefined;
  onSelectEdge: (index: number) => void;
  onSetWhen: (index: number, when: string | undefined) => void;
  onDeleteEdge: (index: number) => void;
}

interface EdgeLabelProps {
  index: number;
  x: number;
  y: number;
  when: string;
  editLabel: string;
  selected: boolean;
  readOnly: boolean;
  onCommit: (when: string | undefined) => void;
}

/** SVG chip at the edge midpoint; double-click opens an inline editor. */
function EdgeLabel({
  index,
  x,
  y,
  when,
  editLabel,
  selected,
  readOnly,
  onCommit,
}: Readonly<EdgeLabelProps>) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(when);
  const inputRef = useRef<HTMLInputElement>(null);
  const width = Math.max(30, when.length * 7.5 + 14);

  useEffect(() => {
    if (editing && !readOnly) inputRef.current?.focus();
  }, [editing, readOnly]);

  if (editing && !readOnly) {
    const commit = (): void => {
      const trimmed = draft.trim();
      onCommit(trimmed === '' ? undefined : trimmed);
      setEditing(false);
    };
    return (
      <foreignObject
        x={x - 70}
        y={y - 14}
        width={140}
        height={28}
        style={{ overflow: 'visible', pointerEvents: 'auto' }}
      >
        <input
          ref={inputRef}
          data-testid="edge-when-input"
          aria-label={editLabel}
          value={draft}
          onChange={(event) => {
            setDraft(event.target.value);
          }}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault();
              commit();
            } else if (event.key === 'Escape') {
              event.preventDefault();
              setEditing(false);
            }
          }}
          onBlur={commit}
          className="h-6 w-full rounded border border-primary bg-card px-1.5 text-[11px] text-foreground outline-none focus-visible:ring-1 focus-visible:ring-ring"
        />
      </foreignObject>
    );
  }

  return (
    <g
      data-testid={`canvas-edge-label-${String(index)}`}
      style={{ pointerEvents: 'auto' }}
      onDoubleClick={() => {
        if (readOnly) return;
        setDraft(when);
        setEditing(true);
      }}
    >
      <rect
        x={x - width / 2}
        y={y - 9}
        width={width}
        height={18}
        rx={9}
        className={cn('fill-card', selected ? 'stroke-primary' : 'stroke-border')}
        strokeWidth={1}
      />
      <text
        x={x}
        y={y + 3.5}
        textAnchor="middle"
        className={cn(
          'select-none text-[11px] font-medium',
          selected ? 'fill-primary' : 'fill-muted-foreground',
        )}
      >
        {when}
      </text>
    </g>
  );
}

/** Parallel back edges between the same pair get their own side lane. */
function backEdgeLanes(body: ProcessBody, positions: Readonly<Record<string, Point>>): number[] {
  const counts = new Map<string, number>();
  return body.edges.map((edge) => {
    const from = positions[edge.from];
    const to = edge.to === null ? undefined : positions[edge.to];
    if (!from || !to) return 0;
    const isBack = to.x <= from.x && !(from.x === to.x && from.y === to.y);
    if (!isBack) return 0;
    const key = `${edge.from}->${edge.to ?? 'null'}`;
    const lane = counts.get(key) ?? 0;
    counts.set(key, lane + 1);
    return lane;
  });
}

/**
 * Single SVG edge layer: rounded orthogonal paths, arrow markers, `when` label
 * chips with inline editing, selection highlight, back-edge side lanes and the
 * pending connection line. Node cards render above this layer.
 */
export const EdgeLayer = memo(function EdgeLayer({
  body,
  positions,
  selection,
  pending,
  readOnly = false,
  onSelectEdge,
  onSetWhen,
  onDeleteEdge,
}: EdgeLayerProps) {
  const t = useText();
  const lanes = backEdgeLanes(body, positions);
  const geometries = body.edges.map((edge, index): EdgeGeometry | null => {
    const from = positions[edge.from];
    const to = edge.to === null ? undefined : positions[edge.to];
    return from && to ? edgeGeometry(from, to, { lane: lanes[index] ?? 0 }) : null;
  });
  const routes = geometries.filter((geometry): geometry is EdgeGeometry => geometry !== null);
  const ordinals = new Map<string, number>();
  body.edges.forEach((edge, index) => {
    if (edge.to !== null) return;
    const from = positions[edge.from];
    if (!from) return;
    const ordinal = ordinals.get(edge.from) ?? 0;
    ordinals.set(edge.from, ordinal + 1);
    const geometry = terminalEdgeGeometry(from, ordinal, Object.values(positions), routes);
    geometries[index] = geometry;
    if (geometry) routes.push(geometry);
  });

  return (
    <svg
      className="pointer-events-none absolute left-0 top-0 overflow-visible"
      style={{ width: 1, height: 1 }}
      aria-hidden="true"
    >
      <defs>
        <marker
          id="urm-arrow"
          viewBox="0 0 10 10"
          refX="9"
          refY="5"
          markerWidth="6"
          markerHeight="6"
          orient="auto-start-reverse"
          className="fill-muted-foreground"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" />
        </marker>
        <marker
          id="urm-arrow-selected"
          viewBox="0 0 10 10"
          refX="9"
          refY="5"
          markerWidth="6"
          markerHeight="6"
          orient="auto-start-reverse"
          className="fill-primary"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" />
        </marker>
      </defs>

      {body.edges.map((edge, index) => {
        // A single unconditional step needs no decorative terminal branch.
        // The transition remains in the model and its inspector.
        if (
          body.nodes.length === 1 &&
          body.edges.every((branch) => branch.to === null && !branch.when)
        )
          return null;
        const geometry = geometries[index];
        if (!geometry) return null;
        const selected = selection.edgeIndexes.includes(index);
        return (
          <g key={`${edge.from}->${edge.to ?? 'null'}:${String(index)}`}>
            {/* Невидимая широкая полоса под линией: тонкое ребро иначе
                попадает под курсор только точным попаданием в 1.5 px. */}
            <path
              data-testid={`canvas-edge-hit-${String(index)}`}
              d={geometry.path}
              fill="none"
              stroke="transparent"
              strokeWidth={12}
              style={{ pointerEvents: 'stroke' }}
              onPointerDown={(event) => {
                event.stopPropagation();
                onSelectEdge(index);
              }}
              onDoubleClick={() => {
                if (!readOnly) onDeleteEdge(index);
              }}
            />
            {edge.to !== null ? (
              <path
                data-testid={`canvas-edge-${String(index)}`}
                d={geometry.path}
                fill="none"
                strokeWidth={selected ? 2 : 1.5}
                className={cn(
                  'cursor-pointer',
                  selected ? 'stroke-primary' : 'stroke-muted-foreground/60',
                )}
                style={{ pointerEvents: 'stroke' }}
                markerEnd={selected ? 'url(#urm-arrow-selected)' : 'url(#urm-arrow)'}
                onPointerDown={(event) => {
                  event.stopPropagation();
                  onSelectEdge(index);
                }}
                onDoubleClick={() => {
                  if (!readOnly) onDeleteEdge(index);
                }}
              />
            ) : null}
            {edge.when ? (
              <EdgeLabel
                index={index}
                x={geometry.label.x}
                y={geometry.label.y}
                when={edge.when}
                editLabel={t('canvasEditWhen')}
                selected={selected}
                readOnly={readOnly}
                onCommit={(when) => {
                  onSetWhen(index, when);
                }}
              />
            ) : null}
          </g>
        );
      })}

      {pending ? (
        <path
          data-testid="canvas-pending-edge"
          d={roundedOrthogonalPath([
            pending.from,
            { x: (pending.from.x + pending.to.x) / 2, y: pending.from.y },
            { x: (pending.from.x + pending.to.x) / 2, y: pending.to.y },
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

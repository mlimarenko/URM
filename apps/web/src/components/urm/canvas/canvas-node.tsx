import { memo, type PointerEvent as ReactPointerEvent } from 'react';
import { AlertTriangle, Trash2 } from 'lucide-react';
import type { ActionDefinition, ProcessNode, RunStep, Violation } from '@/api';
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from '@/components/ui/context-menu';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { graphDiagnosticLabel, stepStatusLabel } from '@/lib/vocabulary';
import { cn } from '@/lib/utils';
import { BlockTypeIcon, blockTypeLabel } from './block-types';
import { nodeDisplayLabel } from './model/node-label';
import { NODE_HEIGHT, NODE_WIDTH, type Point } from './model/types';
import { Pill, type Tone } from '../primitives';

/** Run status of one step, as reported by a run timeline. */
export type RunStepStatus = RunStep['status'];

/** Highlight of an input port while a connection is pending. */
type ConnectTarget = 'valid' | 'invalid';

function statusTone(status: RunStepStatus): Tone {
  switch (status) {
    case 'failed':
      return 'danger';
    case 'succeeded':
      return 'ok';
    case 'running':
      return 'brand';
    default:
      return 'unknown';
  }
}

export interface CanvasNodeProps {
  node: ProcessNode;
  catalog?: readonly ActionDefinition[] | undefined;
  position: Point;
  isStart: boolean;
  isFinish?: boolean | undefined;
  selected: boolean;
  violations?: readonly Violation[] | undefined;
  status?: RunStepStatus | undefined;
  readOnly?: boolean | undefined;
  /** Port highlight while a connection drag is pending; absent means idle. */
  connect?: ConnectTarget | undefined;
  /** Roving tabindex: 0 for the focused node, -1 for the rest. */
  tabIndex?: number | undefined;
  onPointerDown: (event: ReactPointerEvent, id: string) => void;
  onActivate: (id: string) => void;
  onStartConnect?: ((event: ReactPointerEvent, id: string) => void) | undefined;
  onDropConnect?: ((event: ReactPointerEvent, id: string) => void) | undefined;
  onDelete?: ((id: string) => void) | undefined;
}

function subtitleOf(node: ProcessNode, t: ReturnType<typeof useText>): string {
  switch (node.type) {
    case 'action':
      return '';
    case 'condition':
      return '';
    case 'wait':
      return node.until ? t('processGraphWaitUntil', { until: node.until }) : '';
    case 'set':
      return node.values ? Object.keys(node.values).join(', ') : '';
    case 'subflow':
      return node.template ? t('processGraphSubprocess', { template: node.template }) : '';
    case 'approval':
      return node.assignees ?? '';
    case 'form':
      return '';
    default:
      return '';
  }
}

function nodeAriaLabel({
  displayLabel,
  typeLabel,
  id,
  isStart,
  isFinish,
  selected,
  statusLabel,
  violationCount,
  t,
}: Readonly<{
  displayLabel: string;
  typeLabel: string;
  id: string;
  isStart: boolean;
  isFinish?: boolean | undefined;
  selected: boolean;
  statusLabel: string;
  violationCount: number;
  t: ReturnType<typeof useText>;
}>): string {
  return [
    displayLabel === typeLabel ? '' : typeLabel,
    displayLabel,
    id,
    isStart ? t('canvasStart') : '',
    isFinish ? t('canvasNodeFinish') : '',
    selected ? t('canvasSelected') : '',
    statusLabel,
    violationCount > 0 ? t('canvasViolations', { count: violationCount }) : '',
  ]
    .filter((part) => part !== '')
    .join(', ');
}

/** Border highlight of the card: violations win over the start/finish accent. */
function cardBorderClass({
  hasViolations,
  isStart,
  isFinish,
  selected,
}: Readonly<{
  hasViolations: boolean;
  isStart: boolean;
  isFinish: boolean;
  selected: boolean;
}>): string {
  if (hasViolations) return 'border-l-4 border-l-danger';
  if ((isStart || isFinish) && !selected) return 'border-emerald-500/40 shadow-xs';
  return 'border-border';
}

/** 224×72 node card. Memoised: the canvas re-renders on every pan/zoom. */
export const CanvasNode = memo(function CanvasNode({
  node,
  catalog,
  position,
  isStart,
  isFinish = false,
  selected,
  violations,
  status,
  readOnly = false,
  connect,
  tabIndex = -1,
  onPointerDown,
  onActivate,
  onStartConnect,
  onDropConnect,
  onDelete,
}: CanvasNodeProps) {
  const t = useText();
  const { language } = useLanguage();
  const typeLabel = blockTypeLabel(node.type, language);
  const displayLabel = nodeDisplayLabel(node, language, catalog);
  // Сырой id — только технический контекст (aria), не подпись карточки.
  const subtitle = subtitleOf(node, t);
  const violationList = violations ?? [];
  const hasViolations = violationList.length > 0;
  const statusLabel = status ? stepStatusLabel(status, language) : '';

  const ariaLabel = nodeAriaLabel({
    displayLabel,
    typeLabel,
    id: node.id,
    isStart,
    isFinish,
    selected,
    statusLabel,
    violationCount: violationList.length,
    t,
  });

  const card = (
    <button
      type="button"
      data-testid={`canvas-node-${node.id}`}
      aria-label={ariaLabel}
      tabIndex={tabIndex}
      className={cn(
        'group absolute flex cursor-grab select-none items-center gap-2 rounded-md border bg-card px-2.5 text-start transition-colors',
        cardBorderClass({ hasViolations, isStart, isFinish, selected }),
        selected ? 'border-primary ring-1 ring-primary' : 'hover:border-primary/50',
        readOnly ? 'cursor-pointer' : 'active:cursor-grabbing',
      )}
      style={{
        left: position.x,
        top: position.y,
        width: NODE_WIDTH,
        height: NODE_HEIGHT,
      }}
      onPointerDown={(event) => {
        onPointerDown(event, node.id);
      }}
      onClick={(event) => {
        // Native Enter/Space activation has no pointerdown. Mouse selection
        // belongs to the drag hook, including its multi-select semantics.
        if (readOnly || event.detail === 0) onActivate(node.id);
      }}
    >
      {isStart ? (
        <span className="pointer-events-none absolute -top-3 left-3 z-10 flex items-center gap-1.5 rounded-full border border-emerald-500/50 bg-card/90 dark:bg-card/95 backdrop-blur-md px-2.5 py-0.5 text-[10px] font-semibold text-emerald-600 dark:text-emerald-400 shadow-sm shadow-emerald-500/10">
          <span className="size-1.5 rounded-full bg-emerald-500 shadow-xs shadow-emerald-500/50" />
          {t('canvasStart')}
        </span>
      ) : null}
      {isFinish ? (
        <span className="pointer-events-none absolute -top-3 right-3 z-10 flex items-center gap-1.5 rounded-full border border-emerald-500/50 bg-card/90 dark:bg-card/95 backdrop-blur-md px-2.5 py-0.5 text-[10px] font-semibold text-emerald-600 dark:text-emerald-400 shadow-sm shadow-emerald-500/10">
          <span className="size-1.5 rounded-full bg-emerald-500 shadow-xs shadow-emerald-500/50" />
          {t('canvasNodeFinish')}
        </span>
      ) : null}
      <span className="grid size-7 shrink-0 place-items-center rounded-md border border-border bg-muted text-muted-foreground">
        <BlockTypeIcon type={node.type} className="size-4" />
      </span>
      <span className="min-w-0 flex-1">
        <span
          title={displayLabel}
          className="line-clamp-2 break-words text-[13px] font-medium leading-tight text-foreground"
        >
          {displayLabel}
        </span>
        {node.name ? (
          <span className="mt-0.5 block text-[11px] leading-tight text-muted-foreground">
            {typeLabel}
          </span>
        ) : (
          <span
            title={subtitle || undefined}
            className="mt-0.5 block truncate text-[11px] leading-tight text-muted-foreground"
          >
            {subtitle || typeLabel}
          </span>
        )}
      </span>
      {status ? <Pill tone={statusTone(status)}>{statusLabel}</Pill> : null}
      {hasViolations ? (
        <span
          title={violationList
            .map((violation) => graphDiagnosticLabel(violation.code, language))
            .join('\n')}
          className="inline-flex shrink-0 items-center gap-1 rounded bg-danger/15 px-1.5 py-px text-[10px] font-medium text-danger"
        >
          <AlertTriangle className="size-3" aria-hidden="true" />
          {t('canvasViolations', { count: violationList.length })}
        </span>
      ) : null}
      <span
        data-port="in"
        data-connect={connect ?? 'idle'}
        aria-hidden="true"
        className={cn(
          'absolute -left-1.5 top-1/2 size-2.5 -translate-y-1/2 rounded-full border-2 border-card bg-muted-foreground/40 transition-colors',
          connect === 'valid' && 'scale-125 bg-primary ring-2 ring-primary',
          connect === 'invalid' && 'opacity-30',
          connect === undefined &&
            'group-hover:bg-primary group-hover:ring-2 group-hover:ring-primary/40',
        )}
        onPointerDown={(event) => {
          event.stopPropagation();
        }}
        onPointerUp={(event) => {
          onDropConnect?.(event, node.id);
        }}
      />
      <span
        data-port="out"
        aria-hidden="true"
        className="absolute -right-1.5 top-1/2 size-2.5 -translate-y-1/2 cursor-crosshair rounded-full border-2 border-card bg-muted-foreground/40 transition-colors group-hover:bg-primary group-hover:ring-2 group-hover:ring-primary/40"
        onPointerDown={(event) => {
          onStartConnect?.(event, node.id);
        }}
      />
    </button>
  );

  if (readOnly || !onDelete) return card;

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>{card}</ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem
          variant="destructive"
          onSelect={() => {
            onDelete(node.id);
          }}
        >
          <Trash2 className="size-4" aria-hidden="true" />
          {t('canvasDeleteNode')}
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
});

import { memo, type DragEvent, type PointerEvent as ReactPointerEvent, type Ref } from 'react';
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
import { stepStatusLabel } from '@/lib/vocabulary';
import { cn } from '@/lib/utils';
import { BlockTypeIcon, blockTypeLabel } from './block-types';
import { graphViolationLabel } from './model/diagnostics';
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
  measure?: Ref<HTMLButtonElement>;
  isStart: boolean;
  isFinish?: boolean | undefined;
  selected: boolean;
  violations?: readonly Violation[] | undefined;
  status?: RunStepStatus | undefined;
  readOnly?: boolean | undefined;
  dimmed?: boolean | undefined;
  compact?: boolean | undefined;
  /** Port highlight while a connection drag is pending; absent means idle. */
  connect?: ConnectTarget | undefined;
  /** Roving tabindex: 0 for the focused node, -1 for the rest. */
  tabIndex?: number | undefined;
  onPointerDown: (event: ReactPointerEvent, id: string) => void;
  onActivate: (id: string) => void;
  onStartConnect?: ((event: ReactPointerEvent, id: string) => void) | undefined;
  onClickOutPort?: ((id: string, detail?: number) => void) | undefined;
  onDropConnect?: ((event: ReactPointerEvent, id: string) => void) | undefined;
  onClickInPort?: ((id: string) => void) | undefined;
  onDropBlock?: ((event: DragEvent<HTMLButtonElement>, id: string) => void) | undefined;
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
    case 'parallel':
      return '';
    case 'join':
      return node.wait_for ?? '';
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

export const CanvasNode = memo(function CanvasNode({
  node,
  catalog,
  position,
  measure,
  isStart,
  isFinish = false,
  selected,
  violations,
  status,
  readOnly = false,
  dimmed = false,
  compact = false,
  connect,
  tabIndex = -1,
  onPointerDown,
  onActivate,
  onStartConnect,
  onClickOutPort,
  onDropConnect,
  onClickInPort,
  onDropBlock,
  onDelete,
}: CanvasNodeProps) {
  const t = useText();
  const { language } = useLanguage();
  const typeLabel = blockTypeLabel(node.type, language);
  const displayLabel = nodeDisplayLabel(node, language, catalog);
  // Сырой id — только технический контекст (aria), не подпись карточки.
  const subtitle = displayLabel === typeLabel ? subtitleOf(node, t) : typeLabel;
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

  const inputDot = (
    <span
      aria-hidden="true"
      className={cn(
        'pointer-events-none size-[10px] rounded-full border-2 border-card bg-muted-foreground motion-safe:transition-colors',
        !readOnly &&
          connect === undefined &&
          'group-hover:bg-primary group-hover:ring-2 group-hover:ring-primary/40',
        connect === 'valid' && 'scale-125 bg-primary ring-2 ring-primary',
        connect === 'invalid' && 'opacity-30',
      )}
    />
  );
  const outputDot = (
    <span
      aria-hidden="true"
      className={cn(
        'pointer-events-none size-[10px] rounded-full border-2 border-card motion-safe:transition-colors',
        readOnly ? 'bg-muted-foreground' : 'bg-primary',
        !readOnly && 'group-hover:ring-2 group-hover:ring-primary/40',
      )}
    />
  );
  const card = (
    <button
      ref={measure}
      data-node-id={node.id}
      type="button"
      data-testid={`canvas-node-${node.id}`}
      aria-label={ariaLabel}
      aria-pressed={selected}
      tabIndex={tabIndex}
      className={cn(
        'relative flex w-full cursor-pointer select-none items-center gap-[8px] rounded-lg border border-muted-foreground/80 bg-card px-[10px] py-[8px] text-start shadow-xs motion-safe:transition-colors',
        'focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-ring',
        hasViolations && 'border-danger',
        selected
          ? 'border-primary bg-accent ring-1 ring-primary'
          : 'hover:border-primary hover:bg-accent',
      )}
      style={{ minHeight: NODE_HEIGHT }}
      onPointerDown={(event) => {
        onPointerDown(event, node.id);
      }}
      onDragOver={(event) => {
        if (readOnly || !onDropBlock) return;
        event.preventDefault();
        event.stopPropagation();
        event.dataTransfer.dropEffect = 'copy';
      }}
      onDrop={(event) => {
        if (readOnly || !onDropBlock) return;
        onDropBlock(event, node.id);
      }}
      onClick={(event) => {
        // Pointer selection belongs to canvas pointerdown. A click only
        // activates for keyboard/native activation, read-only inspection, or
        // while choosing the target of an armed connection.
        if (readOnly || event.detail === 0 || connect !== undefined) onActivate(node.id);
      }}
    >
      <span
        className={cn(
          'grid size-[28px] shrink-0 place-items-center rounded-md bg-muted text-foreground',
          (isStart || isFinish) && 'bg-ok/10 text-ok',
          selected && 'bg-primary text-primary-foreground',
        )}
      >
        <BlockTypeIcon type={node.type} className="size-[16px]" />
      </span>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5 wrap-anywhere">
        <span
          title={displayLabel}
          className="text-sm font-semibold leading-tight text-balance text-foreground"
        >
          {displayLabel}
        </span>
        {!compact && (subtitle || isStart || isFinish || status || hasViolations) ? (
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs leading-tight text-foreground/70">
            {isStart && <span className="font-medium text-ok">{t('canvasStart')}</span>}
            {isFinish && <span className="font-medium text-ok">{t('canvasNodeFinish')}</span>}
            {subtitle && (
              <span className="min-w-0" title={subtitle}>
                {subtitle}
              </span>
            )}
            {status && <Pill tone={statusTone(status)}>{statusLabel}</Pill>}
            {hasViolations && (
              <span
                title={violationList
                  .map((violation) => graphViolationLabel(violation.code, language))
                  .join('\n')}
                className="inline-flex items-center gap-1 font-medium text-danger"
              >
                <AlertTriangle className="size-3.5 shrink-0" aria-hidden="true" />
                {t('canvasViolations', { count: violationList.length })}
              </span>
            )}
          </span>
        ) : null}
      </span>
    </button>
  );

  const inputPortClassName = cn(
    'absolute -top-px left-1/2 z-10 grid size-6 -translate-x-1/2 -translate-y-1/2 place-items-center rounded-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring',
    readOnly ? 'pointer-events-none' : 'cursor-pointer',
  );
  const outputPortClassName = cn(
    'absolute -bottom-px left-1/2 z-10 grid size-6 -translate-x-1/2 translate-y-1/2 place-items-center rounded-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring',
    readOnly ? 'pointer-events-none' : 'cursor-crosshair',
  );

  const inputPort = readOnly ? (
    <span
      data-port="in"
      data-connect={connect ?? 'idle'}
      aria-hidden="true"
      className={inputPortClassName}
    >
      {inputDot}
    </span>
  ) : (
    <button
      type="button"
      data-port="in"
      data-connect={connect ?? 'idle'}
      aria-label={`${t('canvasTarget')}: ${displayLabel}, ${node.id}`}
      title={t('canvasTarget')}
      className={inputPortClassName}
      onPointerDown={(event) => {
        event.stopPropagation();
      }}
      onPointerUp={(event) => {
        event.stopPropagation();
        onDropConnect?.(event, node.id);
      }}
      onClick={(event) => {
        event.stopPropagation();
        if (onClickInPort) {
          onClickInPort(node.id);
          return;
        }
        if (event.detail === 0) onActivate(node.id);
      }}
    >
      {inputDot}
    </button>
  );

  const outputPort = readOnly ? (
    <span data-port="out" aria-hidden="true" className={outputPortClassName}>
      {outputDot}
    </span>
  ) : (
    <button
      type="button"
      data-port="out"
      aria-label={`${t('canvasPortHint')}: ${displayLabel}, ${node.id}`}
      title={t('canvasPortHint')}
      className={outputPortClassName}
      onPointerDown={(event) => {
        event.stopPropagation();
        onStartConnect?.(event, node.id);
      }}
      onClick={(event) => {
        event.stopPropagation();
        onClickOutPort?.(node.id, event.detail);
      }}
    >
      {outputDot}
    </button>
  );

  const nodeCard =
    readOnly || !onDelete ? (
      card
    ) : (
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

  return (
    <div
      className={cn(
        'group absolute select-none',
        dimmed && !selected && !hasViolations && 'opacity-50',
      )}
      style={{ left: position.x, top: position.y, width: NODE_WIDTH }}
    >
      {nodeCard}
      {inputPort}
      {outputPort}
    </div>
  );
});

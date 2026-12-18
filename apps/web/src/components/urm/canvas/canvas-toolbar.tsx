import { useRef, type ReactNode } from 'react';
import {
  CheckCircle2,
  LayoutGrid,
  List,
  Map,
  Maximize,
  MoreHorizontal,
  Plus,
  Redo2,
  Save,
  Search,
  Undo2,
  Workflow,
  ZoomIn,
  ZoomOut,
} from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { useText } from '@/i18n/messages';

export interface CanvasToolbarProps {
  editingLocked?: boolean;
  zoom: number;
  canUndo: boolean;
  canRedo: boolean;
  minimap: boolean;
  readOnly?: boolean | undefined;
  onZoomIn: () => void;
  onZoomOut: () => void;
  onFit: () => void;
  onAutoLayout: () => void;
  onUndo: () => void;
  onRedo: () => void;
  onToggleMinimap: () => void;
  viewMode?: 'diagram' | 'list' | undefined;
  onToggleViewMode?: ((mode: 'diagram' | 'list') => void) | undefined;
  onValidate?: (() => void) | undefined;
  onOpenSearch?: (() => void) | undefined;
  onOpenPalette?: (() => void) | undefined;
  onSave?: (() => void) | undefined;
}

function IconButton({
  label,
  disabled = false,
  onClick,
  children,
}: Readonly<{
  label: string;
  disabled?: boolean | undefined;
  onClick: () => void;
  children: ReactNode;
}>) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          className="max-lg:size-[44px]"
          aria-label={label}
          disabled={disabled}
          onClick={onClick}
        >
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}

export function CanvasHistoryControls({
  canUndo,
  canRedo,
  onUndo,
  onRedo,
}: Readonly<Pick<CanvasToolbarProps, 'canUndo' | 'canRedo' | 'onUndo' | 'onRedo'>>) {
  const t = useText();
  return (
    <>
      <IconButton label={t('canvasUndo')} disabled={!canUndo} onClick={onUndo}>
        <Undo2 className="size-4" aria-hidden="true" />
      </IconButton>
      <IconButton label={t('canvasRedo')} disabled={!canRedo} onClick={onRedo}>
        <Redo2 className="size-4" aria-hidden="true" />
      </IconButton>
    </>
  );
}

/** Canvas chrome: zoom, fit, auto-layout, history and minimap controls. */
export function CanvasViewModeToggle({
  viewMode,
  onChange,
}: Readonly<{ viewMode: 'diagram' | 'list'; onChange: (mode: 'diagram' | 'list') => void }>) {
  const t = useText();
  return (
    <div
      role="group"
      aria-label={t('canvasViewDiagram')}
      className="inline-flex rounded-md border border-border p-0.5"
    >
      <Button
        type="button"
        variant={viewMode === 'diagram' ? 'secondary' : 'ghost'}
        size="xs"
        aria-pressed={viewMode === 'diagram'}
        onClick={() => {
          onChange('diagram');
        }}
      >
        <Workflow className="size-3.5" aria-hidden="true" />
        {t('canvasViewDiagram')}
      </Button>
      <Button
        type="button"
        variant={viewMode === 'list' ? 'secondary' : 'ghost'}
        size="xs"
        aria-pressed={viewMode === 'list'}
        onClick={() => {
          onChange('list');
        }}
      >
        <List className="size-3.5" aria-hidden="true" />
        {t('canvasViewList')}
      </Button>
    </div>
  );
}

export function CanvasToolbar({
  zoom,
  canUndo,
  canRedo,
  minimap,
  readOnly = false,
  editingLocked = false,
  onZoomIn,
  onZoomOut,
  onFit,
  onAutoLayout,
  onUndo,
  onRedo,
  onToggleMinimap,
  viewMode = 'diagram',
  onToggleViewMode,
  onValidate,
  onOpenSearch,
  onOpenPalette,
  onSave,
}: Readonly<CanvasToolbarProps>) {
  const t = useText();
  const searchAfterMenuClose = useRef(false);
  const tools = useRef<HTMLButtonElement>(null);
  return (
    <div
      data-testid="canvas-toolbar"
      className="flex min-h-12 shrink-0 flex-wrap items-center gap-1 border-b border-border bg-card px-2 py-1 max-sm:gap-0 max-sm:px-1"
    >
      <IconButton label={t('canvasZoomOut')} onClick={onZoomOut}>
        <ZoomOut className="size-4" aria-hidden="true" />
      </IconButton>
      <span className="min-w-11 px-1 text-center font-mono text-xs text-muted-foreground">
        {`${String(Math.round(zoom * 100))}%`}
      </span>
      <IconButton label={t('canvasZoomIn')} onClick={onZoomIn}>
        <ZoomIn className="size-4" aria-hidden="true" />
      </IconButton>
      <span className="mx-0.5 hidden h-5 w-px bg-border sm:block" aria-hidden="true" />
      <IconButton label={t('canvasFit')} onClick={onFit}>
        <Maximize className="size-4" aria-hidden="true" />
      </IconButton>
      <span className="mx-0.5 hidden h-5 w-px bg-border sm:block" aria-hidden="true" />
      {!readOnly ? (
        <CanvasHistoryControls
          canUndo={canUndo && !editingLocked}
          canRedo={canRedo && !editingLocked}
          onUndo={onUndo}
          onRedo={onRedo}
        />
      ) : null}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            ref={tools}
            type="button"
            variant="ghost"
            size="sm"
            className="max-lg:size-[44px] max-lg:min-h-[44px] max-lg:p-0"
            aria-label={t('canvasTools')}
          >
            <MoreHorizontal className="size-4" aria-hidden="true" />
            <span className="hidden lg:inline">{t('canvasTools')}</span>
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="start"
          onCloseAutoFocus={(event) => {
            if (!searchAfterMenuClose.current) return;
            searchAfterMenuClose.current = false;
            // Opening after dismissal keeps Radix from reclaiming the search input's focus.
            event.preventDefault();
            tools.current?.focus({ preventScroll: true });
            onOpenSearch?.();
          }}
        >
          {!readOnly ? (
            <DropdownMenuItem disabled={editingLocked} onSelect={onAutoLayout}>
              <LayoutGrid aria-hidden="true" /> {t('canvasAutoLayout')}
            </DropdownMenuItem>
          ) : null}
          <DropdownMenuItem onSelect={onToggleMinimap}>
            <Map aria-hidden="true" /> {minimap ? t('canvasHideMinimap') : t('canvasShowMinimap')}
          </DropdownMenuItem>
          {onOpenSearch ? (
            <DropdownMenuItem
              onSelect={() => {
                searchAfterMenuClose.current = true;
              }}
            >
              <Search aria-hidden="true" /> {t('canvasSearchAria')}
            </DropdownMenuItem>
          ) : null}
        </DropdownMenuContent>
      </DropdownMenu>
      <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-1 [&>button]:h-auto [&>button]:min-h-8 [&>button]:max-w-full [&>button]:wrap-anywhere [&>button]:whitespace-normal">
        {readOnly ? (
          <span className="rounded bg-muted px-1.5 py-0.5 text-[10px] font-medium text-muted-foreground">
            {t('canvasReadOnly')}
          </span>
        ) : null}
        {onToggleViewMode ? (
          <CanvasViewModeToggle viewMode={viewMode} onChange={onToggleViewMode} />
        ) : null}
        {!readOnly && onValidate ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={editingLocked}
            onClick={onValidate}
          >
            <CheckCircle2 className="size-4" aria-hidden="true" />
            {t('canvasValidate')}
          </Button>
        ) : null}
        {!readOnly && onOpenPalette ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={editingLocked}
            onClick={onOpenPalette}
          >
            <Plus className="size-4" aria-hidden="true" />
            {t('canvasOpenPalette')}
          </Button>
        ) : null}
        {!readOnly && onSave ? (
          <Button type="button" variant="default" size="sm" disabled={readOnly} onClick={onSave}>
            <Save className="size-4" aria-hidden="true" />
            {`${t('canvasSave')} · ${t('processDraft')}`}
          </Button>
        ) : null}
      </div>
    </div>
  );
}

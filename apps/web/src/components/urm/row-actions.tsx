import { cloneElement, type ReactElement, useRef, type MouseEvent, type ReactNode } from 'react';
import { MoreHorizontal } from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { cn } from '@/lib/utils';

const MAX_INLINE_ROW_ACTIONS = 3;

/** Rare operations stay beside their row without competing with its content. */
export interface RowAction {
  label: string;
  onSelect: () => void;
  icon?: ReactNode;
  disabled?: boolean | undefined;
  destructive?: boolean | undefined;
}

/** Primary row operation rendered as a compact icon button with tooltip and accessible name. */
export interface RowInlineAction {
  id: string;
  label: string;
  ariaLabel?: string | undefined;
  icon: ReactNode;
  onSelect?: (() => void) | undefined;
  /** Pre-rendered link element (e.g. TanStack Router `<Link>`) rendered via `asChild`. */
  link?: ReactElement | undefined;
  disabled?: boolean | undefined;
  busy?: boolean | undefined;
  destructive?: boolean | undefined;
  tone?: 'default' | 'primary' | 'ok' | 'danger' | undefined;
}

function inlineToneClass(action: RowInlineAction): string {
  if (action.destructive || action.tone === 'danger') {
    return 'text-muted-foreground hover:bg-danger/10 hover:text-danger';
  }
  if (action.tone === 'ok') {
    return 'text-muted-foreground hover:bg-ok/10 hover:text-ok';
  }
  if (action.tone === 'primary') {
    return 'text-primary hover:bg-primary/10 hover:text-primary';
  }
  return 'text-muted-foreground hover:text-foreground';
}

function stopActionClick(event: MouseEvent): void {
  event.stopPropagation();
}

function RowIconButton({ action }: Readonly<{ action: RowInlineAction }>) {
  const ariaLabel = action.ariaLabel ?? action.label;
  const className = cn('size-8 shrink-0 max-sm:size-11', inlineToneClass(action));

  const button = action.link ? (
    <Button
      asChild
      type="button"
      variant="ghost"
      size="icon"
      className={className}
      aria-label={ariaLabel}
      onClick={stopActionClick}
    >
      {cloneElement(action.link, {}, action.icon)}
    </Button>
  ) : (
    <Button
      type="button"
      variant="ghost"
      size="icon"
      className={className}
      aria-label={ariaLabel}
      aria-busy={action.busy ? true : undefined}
      disabled={Boolean(action.disabled)}
      onClick={(event) => {
        event.stopPropagation();
        action.onSelect?.();
      }}
    >
      {action.icon}
    </Button>
  );

  return (
    <Tooltip>
      <TooltipTrigger asChild>{button}</TooltipTrigger>
      <TooltipContent side="top">{action.label}</TooltipContent>
    </Tooltip>
  );
}

/**
 * Shared row action bar for data tables: up to 3 compact icon-only actions with tooltips,
 * and all additional/rare actions inside the overflow menu (`...`).
 */
export function RowActionBar({
  menuLabel,
  inline = [],
  menu = [],
  className,
}: Readonly<{
  menuLabel: string;
  inline?: readonly RowInlineAction[];
  menu?: readonly RowAction[];
  className?: string | undefined;
}>) {
  const shown = inline.slice(0, MAX_INLINE_ROW_ACTIONS);
  const overflowFromInline: RowAction[] = inline
    .slice(MAX_INLINE_ROW_ACTIONS)
    .filter((item): item is RowInlineAction & { onSelect: () => void } => Boolean(item.onSelect))
    .map((item) => ({
      label: item.label,
      icon: item.icon,
      disabled: item.disabled,
      destructive: item.destructive,
      onSelect: item.onSelect,
    }));
  const overflow = [...overflowFromInline, ...menu];

  if (shown.length === 0 && overflow.length === 0) return null;

  return (
    <div className={cn('flex items-center justify-end gap-1 whitespace-nowrap', className)}>
      {shown.map((action) => (
        <RowIconButton key={action.id} action={action} />
      ))}
      {overflow.length > 0 ? (
        <RowActions label={menuLabel} items={overflow} stopItemClickPropagation />
      ) : null}
    </div>
  );
}

export function RowActions({
  label,
  items,
  stopItemClickPropagation = false,
}: Readonly<{
  label: string;
  items: readonly RowAction[];
  stopItemClickPropagation?: boolean;
}>) {
  const trigger = useRef<HTMLButtonElement>(null);
  const selected = useRef(false);
  return (
    <DropdownMenu
      modal={false}
      onOpenChange={(open) => {
        if (open) selected.current = false;
      }}
    >
      <DropdownMenuTrigger asChild>
        <Button
          ref={trigger}
          variant="ghost"
          size="icon"
          className="size-8 shrink-0 max-sm:size-11"
          aria-label={label}
          onClick={(event) => {
            event.stopPropagation();
          }}
        >
          <MoreHorizontal className="size-4" aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="end"
        onCloseAutoFocus={(event) => {
          if (selected.current) event.preventDefault();
        }}
      >
        {items.map((item) => (
          <DropdownMenuItem
            key={item.label}
            disabled={Boolean(item.disabled)}
            className={item.destructive ? 'text-danger' : undefined}
            onClick={stopItemClickPropagation ? stopActionClick : undefined}
            onSelect={() => {
              // A dialog must remember the persistent trigger, not a disappearing menu item.
              trigger.current?.focus();
              selected.current = true;
              item.onSelect();
            }}
          >
            {item.icon}
            {item.label}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

import { useRef, type ReactNode } from 'react';
import { MoreHorizontal } from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';

/** Rare operations stay beside their row without competing with its content. */
export interface RowAction {
  label: string;
  onSelect: () => void;
  icon?: ReactNode;
  disabled?: boolean | undefined;
  destructive?: boolean | undefined;
}

export function RowActions({
  label,
  items,
}: Readonly<{ label: string; items: readonly RowAction[] }>) {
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
          className="size-8 shrink-0"
          aria-label={label}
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

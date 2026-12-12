import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuTrigger,
} from './context-menu';

function Harness({ onSelect }: Readonly<{ onSelect: () => void }>) {
  return (
    <ContextMenu>
      <ContextMenuTrigger>block area</ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onSelect={onSelect}>Duplicate</ContextMenuItem>
        <ContextMenuSeparator />
        <ContextMenuItem variant="destructive">
          Delete
          <ContextMenuShortcut>Del</ContextMenuShortcut>
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

function openMenu() {
  const onSelect = vi.fn();
  render(
    <I18nProvider>
      <Harness onSelect={onSelect} />
    </I18nProvider>,
  );
  const trigger = screen.getByText('block area');
  trigger.focus();
  return { onSelect, trigger };
}

it('opens with Shift+F10 and activates the focused item from the keyboard', async () => {
  const { onSelect, trigger } = openMenu();
  fireEvent.keyDown(trigger, { key: 'F10', shiftKey: true });
  await waitFor(() => {
    expect(screen.getByRole('menu')).toBeInTheDocument();
  });
  // Radix focuses the first item when the menu opens from the keyboard.
  expect(screen.getByRole('menuitem', { name: 'Duplicate' })).toHaveFocus();
  await userEvent.keyboard('{Enter}');
  expect(onSelect).toHaveBeenCalledTimes(1);
});

it('opens with the ContextMenu key and activates an item by pointer', async () => {
  const { onSelect } = openMenu();
  await userEvent.keyboard('{ContextMenu}');
  const item = await screen.findByRole('menuitem', { name: 'Duplicate' });
  await userEvent.click(item);
  expect(onSelect).toHaveBeenCalledTimes(1);
});

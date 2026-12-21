import { useState } from 'react';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import { Copy, Eye, Pencil, Play } from 'lucide-react';
import { renderPeople } from '@/test/people-render';
import { Dialog, DialogContent, DialogTitle, DialogDescription } from '@/components/ui/dialog';
import { RowActionBar, RowActions } from './row-actions';

function MenuDialog() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <RowActions
        label="Действия: запись"
        items={[
          {
            label: 'Изменить',
            onSelect: () => {
              setOpen(true);
            },
          },
        ]}
      />
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent>
          <DialogTitle>Изменить запись</DialogTitle>
          <DialogDescription>Параметры записи</DialogDescription>
          <input aria-label="Имя" />
        </DialogContent>
      </Dialog>
    </>
  );
}

it('returns keyboard focus to the row menu after dismissing its dialog', async () => {
  renderPeople(<MenuDialog />, { withSession: false });
  const user = userEvent.setup();
  const trigger = screen.getByRole('button', { name: 'Действия: запись' });
  await user.click(trigger);
  await user.click(screen.getByRole('menuitem', { name: 'Изменить' }));
  const dialog = screen.getByRole('dialog');
  await waitFor(() => {
    expect(within(dialog).getByRole('textbox')).toHaveFocus();
  });
  await user.keyboard('{Escape}');
  await waitFor(() => {
    expect(trigger).toHaveFocus();
  });
});

it('renders at most three inline icon buttons and folds extra actions into the overflow menu', async () => {
  const onRowClick = vi.fn();
  const onRun = vi.fn();
  const onEdit = vi.fn();
  const onCopy = vi.fn();
  const onHide = vi.fn();
  renderPeople(
    <div onClick={onRowClick}>
      <RowActionBar
        menuLabel="Действия: процесс"
        inline={[
          { id: 'run', label: 'Запустить', icon: <Play />, onSelect: onRun },
          { id: 'edit', label: 'Изменить', icon: <Pencil />, onSelect: onEdit },
          { id: 'copy', label: 'Копировать', icon: <Copy />, onSelect: onCopy },
          { id: 'hide', label: 'Скрыть', icon: <Eye />, onSelect: onHide },
        ]}
      />
    </div>,
    { withSession: false },
  );
  const user = userEvent.setup();

  expect(screen.getByRole('button', { name: 'Запустить' })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Изменить' })).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Копировать' })).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Скрыть' })).not.toBeInTheDocument();

  await user.click(screen.getByRole('button', { name: 'Запустить' }));
  expect(onRun).toHaveBeenCalledTimes(1);
  expect(onRowClick).not.toHaveBeenCalled();

  await user.click(screen.getByRole('button', { name: 'Действия: процесс' }));
  await user.click(screen.getByRole('menuitem', { name: 'Скрыть' }));
  expect(onHide).toHaveBeenCalledTimes(1);
  expect(onRowClick).not.toHaveBeenCalled();
});

it('follows an inline link from the keyboard without clicking the row', async () => {
  const onRowClick = vi.fn();
  const originalUrl = window.location.href;
  renderPeople(
    <div onClick={onRowClick}>
      <RowActionBar
        menuLabel="Действия: запись"
        inline={[
          {
            id: 'open',
            label: 'Открыть',
            icon: <Eye />,
            link: <a href="#row-action-target" />,
          },
        ]}
      />
      <span id="row-action-target" />
    </div>,
    { withSession: false },
  );
  const user = userEvent.setup();
  await user.tab();
  expect(screen.getByRole('link', { name: 'Открыть' })).toHaveFocus();

  try {
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(window.location.hash).toBe('#row-action-target');
    });
    expect(onRowClick).not.toHaveBeenCalled();
  } finally {
    window.history.replaceState(null, '', originalUrl);
  }
});

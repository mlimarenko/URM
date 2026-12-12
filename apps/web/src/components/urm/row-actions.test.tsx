import { useState } from 'react';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it } from 'vitest';
import { renderPeople } from '@/test/people-render';
import { Dialog, DialogContent, DialogTitle, DialogDescription } from '@/components/ui/dialog';
import { RowActions } from './row-actions';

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

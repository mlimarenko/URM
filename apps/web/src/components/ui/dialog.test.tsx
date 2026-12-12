import { useState } from 'react';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { Dialog, DialogContent, DialogTitle } from './dialog';

function Harness() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        onClick={() => {
          setOpen(true);
        }}
      >
        open
      </button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent aria-describedby={undefined}>
          <DialogTitle>title</DialogTitle>
          <input aria-label="field" />
        </DialogContent>
      </Dialog>
    </>
  );
}

it('returns focus to the element that opened a controlled dialog and names its close button', async () => {
  localStorage.setItem('urm.language', 'ru');
  render(
    <I18nProvider>
      <Harness />
    </I18nProvider>,
  );
  const opener = screen.getByRole('button', { name: 'open' });
  await userEvent.click(opener);
  expect(screen.getByRole('button', { name: 'Закрыть' })).toBeInTheDocument();
  await userEvent.keyboard('{Escape}');
  // Radix returns focus on the next tick after unmounting the focus scope.
  await waitFor(() => {
    expect(document.activeElement).toBe(opener);
  });
});

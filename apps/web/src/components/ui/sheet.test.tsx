import { useState } from 'react';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { closeInspectorOverlay, openInspectorOverlay } from '@/test/overlay';
import { Sheet, SheetContent, SheetTitle } from './sheet';

function Harness({ side = 'right' }: Readonly<{ side?: 'right' | 'bottom' }>) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        onClick={() => {
          setOpen(true);
        }}
      >
        open inspector
      </button>
      <Sheet open={open} onOpenChange={setOpen}>
        <SheetContent side={side} aria-describedby={undefined}>
          <SheetTitle>block</SheetTitle>
          <input aria-label="field" />
        </SheetContent>
      </Sheet>
    </>
  );
}

it('returns focus to the element that opened a controlled sheet and names its close button', async () => {
  localStorage.setItem('urm.language', 'ru');
  render(
    <I18nProvider>
      <Harness />
    </I18nProvider>,
  );
  const opener = screen.getByRole('button', { name: 'open inspector' });
  await userEvent.click(opener);
  expect(screen.getByRole('dialog')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Закрыть' })).toBeInTheDocument();
  await userEvent.keyboard('{Escape}');
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });
  // Radix returns focus on the next tick after unmounting the focus scope.
  await waitFor(() => {
    expect(document.activeElement).toBe(opener);
  });
});

it('closes when the localized close button is pressed', async () => {
  localStorage.setItem('urm.language', 'ru');
  await openInspectorOverlay(
    <I18nProvider>
      <Harness side="bottom" />
    </I18nProvider>,
  );
  await closeInspectorOverlay();
});

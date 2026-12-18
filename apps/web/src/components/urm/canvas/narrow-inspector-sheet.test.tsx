import { useRef, useState } from 'react';
import { screen } from '@testing-library/react';
import { expect, it } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { stubMatchMedia } from '@/test/match-media';
import { closeInspectorOverlay, openInspectorOverlay } from '@/test/overlay';
import { NarrowInspectorSheet } from './narrow-inspector-sheet';
import { useNarrowLayout } from './hooks/use-narrow-layout';

function Harness() {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const { narrow } = useNarrowLayout(ref);
  return (
    <div ref={ref}>
      <button
        type="button"
        onClick={() => {
          setOpen(true);
        }}
      >
        open inspector
      </button>
      {narrow && (
        <NarrowInspectorSheet open={open} onOpenChange={setOpen} title="Параметры блока">
          <p>содержимое инспектора</p>
        </NarrowInspectorSheet>
      )}
    </div>
  );
}

it('opens the inspector in a sheet with the localized close control', async () => {
  localStorage.setItem('urm.language', 'ru');
  stubMatchMedia(true);
  await openInspectorOverlay(
    <I18nProvider>
      <Harness />
    </I18nProvider>,
  );

  expect(screen.getByRole('dialog')).toBeInTheDocument();
  expect(screen.getByText('Параметры блока')).toBeInTheDocument();
  expect(screen.getByText('содержимое инспектора')).toBeInTheDocument();

  await closeInspectorOverlay();
});

it('leaves inspection to the sidebar when there is room', async () => {
  localStorage.setItem('urm.language', 'ru');
  stubMatchMedia(false);
  await openInspectorOverlay(
    <I18nProvider>
      <Harness />
    </I18nProvider>,
  );

  expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
});

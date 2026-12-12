import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect } from 'vitest';
import type { ReactElement } from 'react';

/**
 * Render a controlled overlay and open it through its `open inspector` button.
 * The sheet and the narrow inspector share this open/close path, so both tests
 * assert the same localized close control.
 */
export async function openInspectorOverlay(element: ReactElement): Promise<void> {
  render(element);
  await userEvent.click(screen.getByRole('button', { name: 'open inspector' }));
}

/** Close the overlay with the localized close control and assert the dialog is gone. */
export async function closeInspectorOverlay(): Promise<void> {
  await userEvent.click(screen.getByRole('button', { name: 'Закрыть' }));
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });
}

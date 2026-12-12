import { expect, it } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ThemeProvider } from './ThemeProvider';
import { ThemeToggle } from '@/components/urm/theme-toggle';
import { I18nProvider } from '@/i18n/I18nProvider';

it('switches the same semantic theme for every view and persists the choice', async () => {
  render(
    <I18nProvider>
      <ThemeProvider>
        <ThemeToggle />
      </ThemeProvider>
    </I18nProvider>,
  );
  expect(document.documentElement.classList.contains('light')).toBe(true);
  await userEvent.click(screen.getByRole('button', { name: 'Включить тёмную тему' }));
  expect(document.documentElement.classList.contains('dark')).toBe(true);
  expect(localStorage.getItem('urm.theme')).toBe('dark');
  // The control names the next action, not the current state.
  expect(screen.getByRole('button', { name: 'Включить светлую тему' })).toHaveAccessibleName(
    'Включить светлую тему',
  );
});

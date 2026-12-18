import { describe, expect, it } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ThemeProvider } from './ThemeProvider';
import { useTheme } from './context';

function ThemeToggleHarness() {
  const { theme, toggle } = useTheme();
  return (
    <button type="button" onClick={toggle}>
      {theme}
    </button>
  );
}

describe('ThemeProvider', () => {
  it('clears boot-time inline primary overrides so dark/light branding CSS variables switch cleanly', async () => {
    window.localStorage.setItem('urm.theme', 'light');
    document.documentElement.style.setProperty('--primary', '#123456');
    document.documentElement.style.setProperty('--primary-foreground', '#ffffff');

    render(
      <ThemeProvider>
        <ThemeToggleHarness />
      </ThemeProvider>,
    );

    expect(document.documentElement.style.getPropertyValue('--primary')).toBe('');
    expect(document.documentElement.style.getPropertyValue('--primary-foreground')).toBe('');
    expect(document.documentElement.classList.contains('light')).toBe(true);

    await userEvent.click(screen.getByRole('button', { name: 'light' }));

    expect(document.documentElement.classList.contains('dark')).toBe(true);
    expect(document.documentElement.style.getPropertyValue('--primary')).toBe('');
  });
});

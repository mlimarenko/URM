import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { ThemeContext } from './context';

function initialTheme(): 'light' | 'dark' {
  const stored = window.localStorage.getItem('urm.theme');
  if (stored === 'light' || stored === 'dark') return stored;
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}

export function ThemeProvider({ children }: Readonly<{ children: ReactNode }>) {
  const [theme, setTheme] = useState(initialTheme);
  useEffect(() => {
    // Canonical light is the root default; .dark class enables dark mode.
    document.documentElement.style.removeProperty('--primary');
    document.documentElement.style.removeProperty('--primary-foreground');
    document.documentElement.classList.toggle('dark', theme === 'dark');
    document.documentElement.classList.toggle('light', theme === 'light');
    window.localStorage.setItem('urm.theme', theme);
  }, [theme]);
  const value = useMemo(
    () => ({
      theme,
      toggle: () => {
        setTheme((current) => (current === 'light' ? 'dark' : 'light'));
      },
    }),
    [theme],
  );
  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}

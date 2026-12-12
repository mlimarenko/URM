import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it } from 'vitest';
import { I18nProvider } from './I18nProvider';
import { LanguageToggle } from './LanguageToggle';
import { documentLanguage } from './messages';

it('changes document language and persists the choice from the first screen', async () => {
  localStorage.setItem('urm.language', 'ru');
  render(
    <I18nProvider>
      <LanguageToggle />
    </I18nProvider>,
  );
  expect(document.documentElement.lang).toBe('ru');
  await userEvent.click(screen.getByRole('button', { name: 'Переключить язык на английский' }));
  expect(document.documentElement.lang).toBe('en');
  expect(localStorage.getItem('urm.language')).toBe('en');
  expect(screen.getByRole('button', { name: 'Switch language to Russian' })).toHaveTextContent(
    'RU',
  );
});

it('reads the stored language synchronously so route meta sees it before the provider effect', () => {
  localStorage.setItem('urm.language', 'en');
  document.documentElement.lang = 'ru';
  expect(documentLanguage()).toBe('en');
});
